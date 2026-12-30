/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::time::{Duration, UNIX_EPOCH};

use dom_struct::dom_struct;
use js::realm::CurrentRealm;
use script_bindings::reflector::Reflector;
use servo_constellation_traits::BlobImpl;
use storage_traits::client_storage::connection::{
    FileSystemError, FileSystemRequest, FileSystemResponse, Request, Response,
    StorageManagerRequest, StorageManagerResponse,
};

use crate::dom::RootedPromise;
use crate::dom::bindings::codegen::Bindings::FileSystemHandleBinding::{
    FileSystemHandleKind, FileSystemHandleMethods,
};
use crate::dom::bindings::error::Error;
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::str::USVString;
use crate::dom::file::File;
use crate::dom::filesystemdirectoryhandle::FileSystemDirectoryHandle;
use crate::dom::filesystemfilehandle::FileSystemFileHandle;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::Promise;

#[dom_struct]
pub(crate) struct FileSystemHandle {
    reflector_: Reflector,
    path: String,
    directory: bool,
}

impl FileSystemHandle {
    pub(crate) fn new_inherited(path: String, directory: bool) -> Self {
        Self {
            reflector_: Reflector::new(),
            path,
            directory,
        }
    }

    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    pub(crate) fn child(&self, name: USVString) -> Result<String, FileSystemError> {
        if matches!(name.0.as_str(), "" | "." | "..") || name.0.contains(['/', '\\', '\0']) {
            return Err(FileSystemError::InvalidName);
        }
        Ok(if self.path.is_empty() {
            name.0
        } else {
            format!("{}/{}", self.path, name.0)
        })
    }
}

impl FileSystemHandleMethods<crate::DomTypeHolder> for FileSystemHandle {
    fn Kind(&self) -> FileSystemHandleKind {
        if self.directory {
            FileSystemHandleKind::Directory
        } else {
            FileSystemHandleKind::File
        }
    }

    fn Name(&self) -> USVString {
        USVString(self.path.rsplit('/').next().unwrap_or_default().to_owned())
    }

    fn Remove(
        &self,
        cx: &mut CurrentRealm,
        options:&crate::dom::bindings::codegen::Bindings::FileSystemDirectoryHandleBinding::FileSystemRemoveOptions,
    ) -> RootedPromise {
        request(
            cx,
            &self.global(),
            Ok(FileSystemRequest::Remove {
                path: self.path.clone(),
                recursive: options.recursive,
            }),
        )
    }

    fn IsSameEntry(&self, cx: &mut CurrentRealm, other: &FileSystemHandle) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let same = self.directory == other.directory
            && self.path == other.path
            && self.global().origin().same_origin(&other.global().origin());
        promise.resolve_native(cx, &same);
        promise
    }
}

pub(crate) fn dom_error(error: FileSystemError) -> Error {
    match error {
        FileSystemError::InvalidName => Error::Type(c"Invalid file system name".to_owned()),
        FileSystemError::NotFound => Error::NotFound(None),
        FileSystemError::TypeMismatch => Error::TypeMismatch(None),
        FileSystemError::Locked => Error::NoModificationAllowed(None),
        FileSystemError::NotEmpty => Error::InvalidModification(None),
        FileSystemError::Quota => Error::QuotaExceeded {
            quota: None,
            requested: None,
        },
        FileSystemError::Storage => Error::Operation(None),
    }
}

pub(crate) fn request(
    cx: &mut js::context::JSContext,
    global: &GlobalScope,
    operation: Result<FileSystemRequest, FileSystemError>,
) -> RootedPromise {
    let promise = Promise::new(cx, global);
    let operation = match operation {
        Ok(operation) => operation,
        Err(error) => {
            promise.reject_error(cx, dom_error(error));
            return promise;
        },
    };
    let Some(connection) = global.client_storage_connection() else {
        promise.reject_error(cx, Error::Security(None));
        return promise;
    };
    let source = global.task_manager().storage_task_source().to_sendable();
    let exclusive = matches!(
        &operation,
        FileSystemRequest::CreateWritable {
            exclusive: true,
            ..
        }
    );
    let trusted = TrustedPromise::from(&promise);
    let owner = Trusted::new(global);
    connection.send_request(Request::StorageManager(StorageManagerRequest::FileSystem(operation)), move |response| {
        let result = match response {
            Ok(Response::StorageManager(StorageManagerResponse::FileSystem(result))) => result,
            _ => Err(FileSystemError::Storage),
        };
        source.queue(task!(private_file_system: move |cx| {
            let promise = trusted.root(cx);
            let global = owner.root();
            match result {
                Ok(FileSystemResponse::Handle { path, directory }) => {
                    if directory {
                        let entry = FileSystemDirectoryHandle::new(cx, &global, path);
                        promise.resolve_native(cx, &entry);
                    } else {
                        let entry = FileSystemFileHandle::new(cx, &global, path);
                        promise.resolve_native(cx, &entry);
                    }
                },
                Ok(FileSystemResponse::File { path, bytes, modified }) => {
                    let name = path.rsplit('/').next().unwrap_or_default();
                    let data = BlobImpl::new_from_bytes(bytes.into(), String::new());
                    let file = File::new(cx, &global, data, name.into(), UNIX_EPOCH.checked_add(Duration::from_millis(modified)));
                    file.set_private_path(path);
                    promise.resolve_native(cx, &file);
                },
                Ok(FileSystemResponse::Writable {path, bytes,writer}) => {
                    match crate::dom::filesystemwritablefilestream::FileSystemWritableFileStream::new(cx, &global, path, bytes,writer,exclusive) {
                        Ok(stream) => promise.resolve_native(cx, &stream),
                        Err(error) => promise.reject_error(cx, error),
                    }
                },
                Ok(FileSystemResponse::Entries(_)) => promise.reject_error(cx, Error::Operation(None)),
                Ok(FileSystemResponse::Done) => promise.resolve_native(cx, &()),
                Err(error) => promise.reject_error(cx, dom_error(error)),
            }
        }));
    });
    promise
}

// Only the origin and logical locator are cloned, never a storage connection.
macro_rules! serializable_handle {
    ($handle:ty, $restore:expr) => {
        impl script_bindings::serializable::Serializable<crate::DomTypeHolder> for $handle {
            type Index = servo_base::id::FileSystemHandleIndex;
            type Data = servo_constellation_traits::SerializableFileSystemHandle;

            fn serialize(&self, _: &js::context::NoGC) -> Result<(servo_base::id::FileSystemHandleId, Self::Data), ()> {
                use crate::dom::bindings::inheritance::Castable;
                let origin = self.global().obtain_storage_key().ok_or(())?;
                Ok((servo_base::id::FileSystemHandleId::new(), Self::Data {
                    origin, path: self.upcast::<FileSystemHandle>().path.clone(),
                    directory: self.upcast::<FileSystemHandle>().directory,
                }))
            }
            fn deserialize(cx: &mut js::context::JSContext, owner: &GlobalScope, data: Self::Data)
                -> Result<crate::dom::bindings::root::DomRoot<Self>, ()> {
                if owner.obtain_storage_key().as_ref() != Some(&data.origin) {
                    return Err(());
                }
                ($restore)(cx,owner,data.path,data.directory)
            }
            fn serialized_storage<'a>(data: script_bindings::structuredclone::StructuredData<'a, '_>)
                -> &'a mut Option<rustc_hash::FxHashMap<servo_base::id::FileSystemHandleId, Self::Data>> {
                use script_bindings::structuredclone::StructuredData;
                match data {
                    StructuredData::Reader(r) => &mut r.file_system_handles,
                    StructuredData::Writer(w) => &mut w.file_system_handles,
                }
            }
        }
    };
}
serializable_handle!(
    FileSystemDirectoryHandle,
    |cx, owner, path, directory: bool| {
        if !directory {
            return Err(());
        }
        Ok(FileSystemDirectoryHandle::new(cx, owner, path))
    }
);
serializable_handle!(FileSystemFileHandle, |cx, owner, path, directory: bool| {
    if directory {
        return Err(());
    }
    Ok(FileSystemFileHandle::new(cx, owner, path))
});
serializable_handle!(FileSystemHandle, |cx, owner, path, directory: bool| {
    if directory {
        Ok(crate::dom::bindings::root::DomRoot::upcast(
            FileSystemDirectoryHandle::new(cx, owner, path),
        ))
    } else {
        Ok(crate::dom::bindings::root::DomRoot::upcast(
            FileSystemFileHandle::new(cx, owner, path),
        ))
    }
});
