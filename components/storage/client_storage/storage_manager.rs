/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! StorageManager requests on client storage connections.
//!
//! <https://storage.spec.whatwg.org/#storagemanager>

use super::connection::ClientStorageConnection;
use storage_traits::client_storage::connection::{
    FileSystemError as Error, FileSystemRequest as Request, FileSystemResponse as Response,
};
use storage_traits::client_storage::connection::{StorageManagerRequest, StorageManagerResponse};
use vedro::RegistryEngine;

/// <https://storage.spec.whatwg.org/#storagemanager>
pub(super) fn handle_storage_manager_request<'a, E: RegistryEngine>(
    engine: &mut E,
    connection: &ClientStorageConnection,
    clients: impl Iterator<Item = &'a ClientStorageConnection>,
    request: StorageManagerRequest,
) -> StorageManagerResponse {
    let origin = &connection.origin.serialized_origin;
    match request {
        StorageManagerRequest::FileSystem(operation) => StorageManagerResponse::FileSystem(
            file_operation(engine, connection, clients, operation),
        ),
        StorageManagerRequest::Persisted => {
            StorageManagerResponse::Persisted(engine.persisted(origin))
        },
        StorageManagerRequest::Persist { permission_granted } => {
            StorageManagerResponse::Persist(engine.persist(origin, permission_granted))
        },
        StorageManagerRequest::Estimate => {
            StorageManagerResponse::Estimate(engine.estimate(origin))
        },
    }
}

// The storage thread serializes the conflict check and the registry transaction.
fn file_operation<'a, E: RegistryEngine>(
    engine: &mut E,
    connection: &ClientStorageConnection,
    mut clients: impl Iterator<Item = &'a ClientStorageConnection>,
    operation: Request,
) -> Result<Response, Error> {
    let origin = &connection.origin.serialized_origin;
    match &operation {
        Request::CreateWritable {
            path,
            exclusive,
            writer,
            ..
        } => {
            if connection.writers.borrow().contains_key(writer)
                || clients.any(|client| {
                    client
                        .writers
                        .borrow()
                        .values()
                        .any(|(name, locked)| name == path && (*locked || *exclusive))
                })
            {
                return Err(Error::Locked);
            }
            let registration = (*writer, (path.clone(), *exclusive));
            let response = engine.file_system(origin, operation)?;
            connection
                .writers
                .borrow_mut()
                .insert(registration.0, registration.1);
            return Ok(response);
        },
        Request::Remove { path, .. } => {
            if clients.any(|client| {
                client.writers.borrow().values().any(|(name, _)| {
                    path.is_empty()
                        || name == path
                        || name
                            .strip_prefix(path)
                            .is_some_and(|suffix| suffix.starts_with('/'))
                })
            }) {
                return Err(Error::Locked);
            }
        },
        Request::Replace { path, writer, .. } => {
            if !connection
                .writers
                .borrow_mut()
                .remove(writer)
                .is_some_and(|(name, _)| name == *path)
            {
                return Err(Error::Locked);
            }
        },
        Request::ValidateSource { writer, .. } => {
            let id = *writer;
            let result = engine.file_system(origin, operation);
            if result.is_err() {
                connection.writers.borrow_mut().remove(&id);
            }
            return result;
        },
        Request::Discard { writer } => {
            connection.writers.borrow_mut().remove(writer);
            return Ok(Response::Done);
        },
        _ => {},
    }
    engine.file_system(origin, operation)
}
