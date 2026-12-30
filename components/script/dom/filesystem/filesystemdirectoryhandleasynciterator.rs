/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::FileSystemDirectoryHandleBinding::FileSystemDirectoryHandleAsyncIteratorMethods;
use crate::dom::bindings::codegen::Bindings::IterableIteratorBinding::{
    IterableKeyAndValueResult, IterableKeyOrValueResult,
};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::filesystemdirectoryhandle::FileSystemDirectoryHandle;
use crate::dom::filesystemfilehandle::FileSystemFileHandle;
use crate::dom::filesystemhandle::dom_error;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::jsapi::Heap;
use js::jsval::UndefinedValue;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use std::collections::VecDeque;
use storage_traits::client_storage::connection::{
    FileSystemError, FileSystemRequest, FileSystemResponse, Request, Response,
    StorageManagerRequest, StorageManagerResponse,
};

#[derive(JSTraceable, MallocSizeOf, PartialEq)]
pub(crate) enum Mode {
    Keys,
    Values,
    Entries,
}

#[dom_struct]
pub(crate) struct FileSystemDirectoryHandleAsyncIterator {
    reflector: Reflector,
    path: String,
    mode: Mode,
    entries: DomRefCell<Option<VecDeque<(String, bool)>>>,
    pending: DomRefCell<VecDeque<TracedPromise>>,
}

impl FileSystemDirectoryHandleAsyncIterator {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        path: &str,
        mode: Mode,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                path: path.to_owned(),
                mode,
                entries: Default::default(),
                pending: Default::default(),
            }),
            global,
        )
    }

    fn advance(&self, cx: &mut JSContext, result: &RootedPromise) {
        let next = self
            .entries
            .borrow_mut()
            .as_mut()
            .and_then(VecDeque::pop_front);
        let mut item = IterableKeyOrValueResult::empty();
        let Some((path, directory)) = next else {
            item.done = true;
            result.resolve_native(cx, &item);
            return;
        };
        let global = self.global();
        rooted!(&in(cx) let mut key = UndefinedValue());
        rooted!(&in(cx) let mut value = UndefinedValue());
        path.rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned()
            .to_jsval(cx, key.handle_mut());
        if self.mode != Mode::Keys {
            if directory {
                FileSystemDirectoryHandle::new(cx, &global, path).to_jsval(cx, value.handle_mut());
            } else {
                FileSystemFileHandle::new(cx, &global, path).to_jsval(cx, value.handle_mut());
            }
        }
        if self.mode == Mode::Entries {
            let mut pair = IterableKeyAndValueResult::empty();
            pair.done = false;
            pair.value = Some(vec![Heap::boxed(key.get()), Heap::boxed(value.get())]);
            result.resolve_native(cx, &pair);
        } else {
            item.done = false;
            item.value.set(if self.mode == Mode::Keys {
                key.get()
            } else {
                value.get()
            });
            result.resolve_native(cx, &item);
        }
    }
}

impl FileSystemDirectoryHandleAsyncIteratorMethods<crate::DomTypeHolder>
    for FileSystemDirectoryHandleAsyncIterator
{
    fn Next(&self, cx: &mut JSContext) -> Fallible<RootedPromise> {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        if self.entries.borrow().is_some() {
            self.advance(cx, &promise);
            return Ok(promise);
        }
        let connection = global
            .client_storage_connection()
            .ok_or(Error::Security(None))?;
        self.pending.borrow_mut().push_back(promise.to_traced());
        if self.pending.borrow().len() == 1 {
            let owner = Trusted::new(self);
            let source = global.task_manager().storage_task_source().to_sendable();
            let operation = FileSystemRequest::List(self.path.clone());
            connection.send_request(
                Request::StorageManager(StorageManagerRequest::FileSystem(operation)),
                move |response| {
                    let entries = match response {
                        Ok(Response::StorageManager(StorageManagerResponse::FileSystem(Ok(
                            FileSystemResponse::Entries(entries),
                        )))) => Ok(entries),
                        Ok(Response::StorageManager(StorageManagerResponse::FileSystem(Err(
                            err,
                        )))) => Err(err),
                        _ => Err(FileSystemError::Storage),
                    };
                    source.queue(task!(private_directory_entries: move |cx| {
                    let iterator = owner.root();
                    let (entries,mut failure) = match entries {
                        Ok(entries) => (entries,None),
                        Err(error) => (Vec::new(),Some(error)),
                    };
                    *iterator.entries.borrow_mut() = Some(entries.into());
                    loop {
                        let Some(pending) = iterator.pending.borrow_mut().pop_front() else {break};
                        let result = pending.root(cx);
                        if let Some(error) = failure.take() {
                            result.reject_error(cx,dom_error(error));
                        } else {
                            iterator.advance(cx,&result);
                        }
                    }
                }));
                },
            );
        }
        Ok(promise)
    }
}
