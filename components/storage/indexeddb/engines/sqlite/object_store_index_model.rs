/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use rusqlite::Row;
use rusqlite::types::{Value, ValueRef};

/// Preserve the existing TEXT representation for Unicode scalar values.
/// SQLite TEXT cannot represent lone surrogates, so store those DOMStrings
/// as little-endian UTF-16 blobs, distinct from any valid TEXT name.
pub(super) fn sql_name(units: &[u16]) -> Value {
    match String::from_utf16(units) {
        Ok(name) => Value::Text(name),
        Err(_) => Value::Blob(units.iter().flat_map(|unit| unit.to_le_bytes()).collect()),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Model {
    pub id: i32,
    pub object_store_id: i32,
    pub name: Vec<u16>,
    pub key_path: Vec<u8>,
    pub unique_index: bool,
    pub multi_entry_index: bool,
}

impl TryFrom<&Row<'_>> for Model {
    type Error = rusqlite::Error;

    fn try_from(value: &Row) -> Result<Self, Self::Error> {
        Ok(Self {
            id: value.get(0)?,
            object_store_id: value.get(1)?,
            name: match value.get_ref(2)? {
                ValueRef::Text(_) => value.get::<_, String>(2)?.encode_utf16().collect(),
                ValueRef::Blob(bytes) if bytes.len() % 2 == 0 => bytes
                    .chunks_exact(2)
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect(),
                other => {
                    return Err(rusqlite::Error::InvalidColumnType(
                        2,
                        "name".into(),
                        other.data_type(),
                    ));
                },
            },
            key_path: value.get(3)?,
            unique_index: value.get(4)?,
            multi_entry_index: value.get(5)?,
        })
    }
}
