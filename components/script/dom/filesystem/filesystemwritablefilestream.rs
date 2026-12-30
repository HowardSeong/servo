/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::UndefinedValue;
use js::realm::CurrentRealm;
use js::rust::HandleValue;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;
use storage_traits::client_storage::connection::FileSystemRequest;

use crate::dom::bindings::codegen::Bindings::BlobBinding::EndingType;
use crate::dom::bindings::codegen::Bindings::FileSystemFileHandleBinding::FileSystemWritableFileStreamMode;
use crate::dom::bindings::codegen::Bindings::FileSystemWritableFileStreamBinding::{
    FileSystemWritableFileStreamMethods, WriteCommandType, WriteParams,
};
use crate::dom::bindings::codegen::Bindings::QueuingStrategyBinding::QueuingStrategy;
use crate::dom::bindings::codegen::UnionTypes::ArrayBufferOrArrayBufferViewOrBlobOrString as Part;
use crate::dom::bindings::codegen::UnionTypes::ArrayBufferOrArrayBufferViewOrBlobOrUSVStringOrWriteParams as Chunk;
use crate::dom::bindings::conversions::{FromJSValConvertible, ToJSValConvertible};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::blob::process_blob_parts;
use crate::dom::file::File;
use crate::dom::filesystemhandle::request;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::stream::countqueuingstrategy::extract_size_algorithm;
use crate::dom::stream::writablestream::WritableStream;
use crate::dom::stream::writablestreamdefaultcontroller::{
    UnderlyingSinkTypeRef, WritableStreamDefaultController,
};

/// Each writer has a private staging buffer. Only a successful close publishes
/// it, through one transaction on the origin's client storage connection.
#[dom_struct]
pub(crate) struct FileSystemWritableFileStream {
    stream: WritableStream,
    path: String,
    writer: u64,
    exclusive: bool,
    buffer: DomRefCell<Vec<u8>>,
    cursor: Cell<u64>,
}

impl FileSystemWritableFileStream {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        path: String,
        bytes: Vec<u8>,
        writer: u64,
        exclusive: bool,
    ) -> Fallible<DomRoot<Self>> {
        let file = reflect_dom_object(
            cx,
            Box::new(Self {
                stream: WritableStream::new_inherited(),
                path,
                writer,
                exclusive,
                buffer: DomRefCell::new(bytes),
                cursor: Cell::new(0),
            }),
            global,
        );
        let size = extract_size_algorithm(cx, &QueuingStrategy::default());
        let controller = WritableStreamDefaultController::new(
            cx,
            global,
            UnderlyingSinkTypeRef::File(&file),
            1.0,
            size,
        );
        controller.setup(cx, global, &file.stream)?;
        Ok(file)
    }

    fn enqueue(&self, cx: &mut CurrentRealm, value: &impl ToJSValConvertible) -> RootedPromise {
        let global = self.global();
        let writer = match self.stream.aquire_default_writer(cx, &global) {
            Ok(writer) => writer,
            Err(error) => {
                let promise = Promise::new(cx, &global);
                promise.reject_error(cx, error);
                return promise;
            },
        };
        rooted!(&in(cx) let mut chunk = UndefinedValue());
        value.to_jsval(cx, chunk.handle_mut());
        let result = writer.write(cx, &global, chunk.handle());
        writer.release(cx, &global);
        result
    }

    pub(crate) fn commit(&self, cx: &mut JSContext) -> RootedPromise {
        let bytes = std::mem::take(&mut *self.buffer.borrow_mut());
        request(
            cx,
            &self.global(),
            Ok(FileSystemRequest::Replace {
                path: self.path.clone(),
                bytes,
                writer: self.writer,
            }),
        )
    }

    pub(crate) fn discard(&self, cx: &mut JSContext) -> RootedPromise {
        *self.buffer.borrow_mut() = Vec::new();
        request(
            cx,
            &self.global(),
            Ok(FileSystemRequest::Discard {
                writer: self.writer,
            }),
        )
    }

    pub(crate) fn apply_chunk(&self, cx: &mut JSContext, chunk: HandleValue) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        let mut source = None;
        match self.apply(cx, chunk, &mut source) {
            Ok(()) if source.is_some() => {
                // The write is still staged. Reject it and release its lock if
                // the source disappeared since getFile() returned a snapshot.
                return request(
                    cx,
                    &self.global(),
                    Ok(FileSystemRequest::ValidateSource {
                        writer: self.writer,
                        path: source.unwrap(),
                    }),
                );
            },
            Ok(()) => promise.resolve_native(cx, &()),
            Err(error) => {
                self.discard(cx).set_promise_is_handled(cx);
                promise.reject_error(cx, error);
            },
        }
        promise
    }

    fn resize(buffer: &mut Vec<u8>, size: u64) -> Fallible<()> {
        // Bound the staging allocation even for a seek to an enormous offset.
        let quota = || Error::QuotaExceeded {
            quota: None,
            requested: None,
        };
        if size > 64 * 1024 * 1024 {
            return Err(quota());
        }
        let len = size as usize;
        buffer
            .try_reserve(len.saturating_sub(buffer.len()))
            .map_err(|_| quota())?;
        buffer.resize(len, 0);
        Ok(())
    }

    fn apply(
        &self,
        cx: &mut JSContext,
        chunk: HandleValue,
        source: &mut Option<String>,
    ) -> Fallible<()> {
        let invalid = || Error::Type(c"Invalid file write command".to_owned());
        let js::conversions::ConversionResult::Success(data) =
            Chunk::from_jsval(cx, chunk, ()).map_err(|_| Error::JSFailed)?
        else {
            return Err(invalid());
        };
        let blob = match &data {
            Chunk::Blob(blob) => Some(blob),
            Chunk::WriteParams(params) => match &params.data {
                Some(Some(Part::Blob(blob))) => Some(blob),
                _ => None,
            },
            _ => None,
        };
        if let Some(file) = blob.and_then(|blob| blob.downcast::<File>()) {
            *source = file.private_path().map(str::to_owned);
        }
        let mut position = self.cursor.get();
        let bytes = match data {
            Chunk::WriteParams(params) => {
                let params = params.into_inner();
                match params.type_ {
                    WriteCommandType::Seek => {
                        self.cursor
                            .set(params.position.flatten().ok_or(Error::Syntax(None))?);
                        return Ok(());
                    },
                    WriteCommandType::Truncate => {
                        let size = params.size.flatten().ok_or(Error::Syntax(None))?;
                        Self::resize(&mut self.buffer.borrow_mut(), size)?;
                        self.cursor.set(position.min(size));
                        return Ok(());
                    },
                    WriteCommandType::Write => {
                        position = params.position.flatten().unwrap_or(position);
                        let part = params
                            .data
                            .ok_or(Error::Syntax(None))?
                            .ok_or_else(invalid)?;
                        process_blob_parts(cx.no_gc(), vec![part], EndingType::Transparent)
                            .map_err(|_| Error::Operation(None))?
                    },
                }
            },
            Chunk::USVString(text) => text.0.into_bytes(),
            Chunk::ArrayBuffer(buffer) => buffer
                .as_slice_safe(cx.no_gc())
                .ok_or_else(invalid)?
                .to_vec(),
            Chunk::ArrayBufferView(view) => {
                view.as_slice_safe(cx.no_gc()).ok_or_else(invalid)?.to_vec()
            },
            Chunk::Blob(blob) => blob
                .get_bytes()
                .map_err(|_| Error::Operation(None))?
                .to_vec(),
        };
        let end = position
            .checked_add(bytes.len() as u64)
            .ok_or_else(invalid)?;
        let mut buffer = self.buffer.borrow_mut();
        if end > buffer.len() as u64 {
            Self::resize(&mut buffer, end)?;
        }
        buffer[position as usize..end as usize].copy_from_slice(&bytes);
        self.cursor.set(end);
        Ok(())
    }
}

impl FileSystemWritableFileStreamMethods<crate::DomTypeHolder> for FileSystemWritableFileStream {
    fn Mode(&self) -> FileSystemWritableFileStreamMode {
        if self.exclusive {
            FileSystemWritableFileStreamMode::Exclusive
        } else {
            FileSystemWritableFileStreamMode::Siloed
        }
    }

    fn Write(&self, cx: &mut CurrentRealm, data: Chunk) -> RootedPromise {
        self.enqueue(cx, &data)
    }

    fn Seek(&self, cx: &mut CurrentRealm, position: u64) -> RootedPromise {
        self.enqueue(
            cx,
            &WriteParams {
                type_: WriteCommandType::Seek,
                position: Some(Some(position)),
                size: None,
                data: None,
            },
        )
    }

    fn Truncate(&self, cx: &mut CurrentRealm, size: u64) -> RootedPromise {
        self.enqueue(
            cx,
            &WriteParams {
                type_: WriteCommandType::Truncate,
                size: Some(Some(size)),
                position: None,
                data: None,
            },
        )
    }
}
