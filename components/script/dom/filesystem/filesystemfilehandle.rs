/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use script_bindings::reflector::reflect_dom_object;
use storage_traits::client_storage::connection::FileSystemRequest;

use crate::dom::RootedPromise;
use crate::dom::bindings::codegen::Bindings::FileSystemFileHandleBinding::{
    FileSystemCreateWritableOptions, FileSystemFileHandleMethods, FileSystemWritableFileStreamMode,
};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::filesystemhandle::{FileSystemHandle, request};
use crate::dom::globalscope::GlobalScope;

#[dom_struct]
pub(crate) struct FileSystemFileHandle {
    handle: FileSystemHandle,
}

impl FileSystemFileHandle {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope, path: String) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                handle: FileSystemHandle::new_inherited(path, false),
            }),
            global,
        )
    }
}

impl FileSystemFileHandleMethods<crate::DomTypeHolder> for FileSystemFileHandle {
    fn CreateWritable(
        &self,
        cx: &mut CurrentRealm,
        options: &FileSystemCreateWritableOptions,
    ) -> RootedPromise {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_WRITER: AtomicU64 = AtomicU64::new(1);
        let writer = NEXT_WRITER.fetch_add(1, Ordering::Relaxed);
        request(
            cx,
            &self.global(),
            Ok(FileSystemRequest::CreateWritable {
                path: self.handle.path().to_owned(),
                keep: options.keepExistingData,
                writer,
                exclusive: options.mode == FileSystemWritableFileStreamMode::Exclusive,
            }),
        )
    }

    fn GetFile(&self, cx: &mut CurrentRealm) -> RootedPromise {
        request(
            cx,
            &self.global(),
            Ok(FileSystemRequest::Read(self.handle.path().to_owned())),
        )
    }
}
