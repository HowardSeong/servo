/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use script_bindings::reflector::reflect_dom_object;
use storage_traits::client_storage::connection::FileSystemRequest;

use crate::dom::RootedPromise;
use crate::dom::bindings::codegen::Bindings::FileSystemDirectoryHandleBinding::{
    FileSystemDirectoryHandleMethods, FileSystemGetDirectoryOptions, FileSystemGetFileOptions,
    FileSystemRemoveOptions,
};
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::USVString;
use crate::dom::filesystemdirectoryhandleasynciterator::{
    FileSystemDirectoryHandleAsyncIterator, Mode,
};
use crate::dom::filesystemhandle::{FileSystemHandle, request};
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::Promise;

#[dom_struct]
pub(crate) struct FileSystemDirectoryHandle {
    handle: FileSystemHandle,
}

impl FileSystemDirectoryHandle {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope, path: String) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                handle: FileSystemHandle::new_inherited(path, true),
            }),
            global,
        )
    }
}

impl FileSystemDirectoryHandleMethods<crate::DomTypeHolder> for FileSystemDirectoryHandle {
    fn Keys(
        &self,
        cx: &mut JSContext,
    ) -> Fallible<DomRoot<FileSystemDirectoryHandleAsyncIterator>> {
        Ok(FileSystemDirectoryHandleAsyncIterator::new(
            cx,
            &self.global(),
            self.handle.path(),
            Mode::Keys,
        ))
    }

    fn Values(
        &self,
        cx: &mut JSContext,
    ) -> Fallible<DomRoot<FileSystemDirectoryHandleAsyncIterator>> {
        Ok(FileSystemDirectoryHandleAsyncIterator::new(
            cx,
            &self.global(),
            self.handle.path(),
            Mode::Values,
        ))
    }

    fn Entries(
        &self,
        cx: &mut JSContext,
    ) -> Fallible<DomRoot<FileSystemDirectoryHandleAsyncIterator>> {
        Ok(FileSystemDirectoryHandleAsyncIterator::new(
            cx,
            &self.global(),
            self.handle.path(),
            Mode::Entries,
        ))
    }

    fn GetDirectoryHandle(
        &self,
        cx: &mut CurrentRealm,
        name: USVString,
        options: &FileSystemGetDirectoryOptions,
    ) -> RootedPromise {
        request(
            cx,
            &self.global(),
            self.handle.child(name).map(|path| FileSystemRequest::Open {
                path,
                directory: true,
                create: options.create,
            }),
        )
    }

    fn GetFileHandle(
        &self,
        cx: &mut CurrentRealm,
        name: USVString,
        options: &FileSystemGetFileOptions,
    ) -> RootedPromise {
        request(
            cx,
            &self.global(),
            self.handle.child(name).map(|path| FileSystemRequest::Open {
                path,
                directory: false,
                create: options.create,
            }),
        )
    }

    fn RemoveEntry(
        &self,
        cx: &mut CurrentRealm,
        name: USVString,
        options: &FileSystemRemoveOptions,
    ) -> RootedPromise {
        request(
            cx,
            &self.global(),
            self.handle
                .child(name)
                .map(|path| FileSystemRequest::Remove {
                    path,
                    recursive: options.recursive,
                }),
        )
    }

    fn Resolve(&self, cx: &mut CurrentRealm, other: &FileSystemHandle) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let relative = if !self.global().origin().same_origin(&other.global().origin()) {
            None
        } else if other.path() == self.handle.path() {
            Some(Vec::new())
        } else {
            let rest = if self.handle.path().is_empty() {
                Some(other.path())
            } else {
                other
                    .path()
                    .strip_prefix(self.handle.path())
                    .and_then(|tail| tail.strip_prefix('/'))
            };
            rest.map(|tail| {
                tail.split('/')
                    .map(|part| USVString(part.to_owned()))
                    .collect::<Vec<_>>()
            })
        };
        promise.resolve_native(cx, &relative);
        promise
    }
}
