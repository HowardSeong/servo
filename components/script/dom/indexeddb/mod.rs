/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

pub(crate) mod idbcursor;
pub(crate) mod idbcursorwithvalue;
pub(crate) mod idbdatabase;
pub(crate) mod idbfactory;
pub(crate) mod idbindex;
pub(crate) mod idbkeyrange;
pub(crate) mod idbobjectstore;
pub(crate) mod idbopendbrequest;
pub(crate) mod idbrequest;
pub(crate) mod idbtransaction;
pub(crate) mod idbversionchangeevent;
mod key;

/// Before OPFS, IndexedDB records ended after the crypto key map. Preserve
/// the binary prefix and supply a missing final Option only for legacy data.
fn decode_record(
    bytes: &[u8],
) -> Result<servo_constellation_traits::StructuredSerializedData, postcard::Error> {
    match postcard::from_bytes(bytes) {
        Err(postcard::Error::DeserializeUnexpectedEnd) => {
            let mut legacy = bytes.to_vec();
            legacy.push(0); // postcard's encoding of None for file_system_handles.
            let (record, rest) = postcard::take_from_bytes::<
                servo_constellation_traits::StructuredSerializedData,
            >(&legacy)?;
            if !rest.is_empty() || record.file_system_handles.is_some() {
                return Err(postcard::Error::DeserializeUnexpectedEnd);
            }
            Ok(record)
        },
        result => result,
    }
}
