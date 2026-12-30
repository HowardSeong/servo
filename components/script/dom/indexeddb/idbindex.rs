/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::gc::MutableHandleValue;
use js::jsapi::Heap;
use js::jsval::{JSVal, UndefinedValue};
use js::rust::HandleValue;
use profile_traits::generic_callback::GenericCallback;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::IDBIndexBinding::IDBIndexMethods;
use script_bindings::codegen::GenericBindings::IDBTransactionBinding::IDBTransactionMode;
use script_bindings::domstring::TracedDOMString;
use script_bindings::error::{Error, ErrorResult, Fallible};
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::str::DOMString;
use servo_base::generic_channel::{GenericSend, SendError};
use storage_traits::indexeddb::{
    AsyncOperation, AsyncReadOnlyOperation, AsyncSchemaOperation, BackendResult,
    CreateObjectResult, IndexedDBKeyRange, IndexedDBKeyType, IndexedDBRecord, IndexedDBThreadMsg,
};

use crate::dom::bindings::codegen::Bindings::IDBCursorBinding::IDBCursorDirection;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::structuredclone;
use crate::dom::globalscope::GlobalScope;
use crate::dom::idbobjectstore::KeyPath;
use crate::dom::indexeddb::idbcursor::{IDBCursor, IterationParam, ObjectStoreOrIndex};
use crate::dom::indexeddb::idbcursorwithvalue::IDBCursorWithValue;
use crate::dom::indexeddb::idbobjectstore::IDBObjectStore;
use crate::dom::indexeddb::idbrequest::{IDBRequest, IdbResult, RecordQuery};
use crate::dom::indexeddb::key::{ExtractionResult, convert_value_to_key_range, extract_key};
use crate::realms::enter_auto_realm;

use storage_traits::indexeddb::{IndexReadKind as ReadKind, IndexResult};

#[derive(Clone)]
pub(crate) struct IndexRead {
    index: Trusted<IDBIndex>,
    range: IndexedDBKeyRange,
    limit: Option<u32>,
    kind: ReadKind,
}

// Multi-entry keys share their serialized value until a result is selected.
pub(crate) struct RecordView<'a> {
    pub key: IndexedDBKeyType,
    pub primary_key: IndexedDBKeyType,
    pub value: &'a [u8],
}

impl IndexRead {
    pub(crate) fn resolve(&self, cx: &mut JSContext, result: IndexResult) -> Fallible<IdbResult> {
        let records = match result {
            IndexResult::Keys(keys) => {
                return Ok(if matches!(self.kind, ReadKind::Key) {
                    keys.into_iter().next().into()
                } else {
                    IdbResult::Keys(keys)
                });
            },
            IndexResult::Values(values) => {
                return Ok(if matches!(self.kind, ReadKind::Value) {
                    values.into_iter().next().into()
                } else {
                    IdbResult::Values(values)
                });
            },
            IndexResult::Count(count) => return Ok(IdbResult::Count(count)),
            IndexResult::Unindexed(records) => records,
        };
        let index = self.index.root();
        let mut rows = index.records(cx, &records, &self.range)?;
        if let Some(limit) = self.limit.filter(|limit| *limit != 0) {
            rows.truncate(limit as usize);
        }
        Ok(match self.kind {
            ReadKind::Count => IdbResult::Count(rows.len() as u64),
            ReadKind::Key => rows.into_iter().next().map(|row| row.primary_key).into(),
            ReadKind::Value => rows.first().map(|row| row.value.to_vec()).into(),
            ReadKind::Keys => {
                IdbResult::Keys(rows.into_iter().map(|row| row.primary_key).collect())
            },
            ReadKind::Values => {
                IdbResult::Values(rows.into_iter().map(|row| row.value.to_vec()).collect())
            },
        })
    }
}

#[dom_struct]
pub(crate) struct IDBIndex {
    reflector_: Reflector,
    object_store: Dom<IDBObjectStore>,
    name: DomRefCell<TracedDOMString>,
    multi_entry: bool,
    unique: bool,
    key_path: KeyPath,
    #[ignore_malloc_size_of = "mozjs"]
    cached_key_path: Heap<JSVal>,
}

impl IDBIndex {
    pub fn new_inherited(
        object_store: &IDBObjectStore,
        name: DOMString,
        multi_entry: bool,
        unique: bool,
        key_path: KeyPath,
    ) -> IDBIndex {
        IDBIndex {
            reflector_: Reflector::new(),
            object_store: Dom::from_ref(object_store),
            name: DomRefCell::new(name.traced()),
            multi_entry,
            unique,
            key_path,
            cached_key_path: Heap::default(),
        }
    }

    pub fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        object_store: &IDBObjectStore,
        name: DOMString,
        multi_entry: bool,
        unique: bool,
        key_path: KeyPath,
    ) -> DomRoot<IDBIndex> {
        reflect_dom_object(
            cx,
            Box::new(IDBIndex::new_inherited(
                object_store,
                name,
                multi_entry,
                unique,
                key_path,
            )),
            global,
        )
    }

    /// Snapshot names before later script can rename or delete the handles.
    pub(crate) fn populate(&self) -> ErrorResult {
        let trusted = Trusted::new(self);
        let transaction = self.object_store.transaction();
        let store_name = self.object_store.get_name().to_string();
        let index_name = Self::name_units(&self.Name());
        let tasks = self
            .global()
            .task_manager()
            .database_access_task_source()
            .to_sendable();
        let callback = GenericCallback::new(move |records: Result<BackendResult<Vec<IndexedDBRecord>>, SendError>| {
            let trusted = trusted.clone();
            let store_name = store_name.clone();
            let index_name = index_name.clone();
            tasks.queue(task!(populate_index: move |cx| {
                let index = trusted.root();
                let transaction = index.object_store.transaction();
                if transaction.is_aborting() {
                    return;
                }
                let mut realm = enter_auto_realm(cx, &*index);
                let result = records.ok().and_then(Result::ok).ok_or(Error::Operation(None))
                    .and_then(|values| index.install_entries(&mut realm, store_name, index_name, values));
                if result.is_err() {
                    transaction.finish_index(&mut realm, result);
                }
            }));
        }).map_err(|_| Error::Operation(None))?;
        transaction
            .send_operation(IndexedDBThreadMsg::AsyncSchemaOperation {
                origin: self.global().origin().immutable().clone(),
                database_name: transaction.get_db_name().to_string(),
                store_name: self.object_store.get_name().to_string(),
                operation: AsyncSchemaOperation::ReadIndexRecords { callback },
                transaction_serial_number: transaction.get_serial_number(),
            })
            .map_err(|_| Error::Operation(None))
    }

    fn install_entries(
        &self,
        cx: &mut JSContext,
        store_name: String,
        index_name: Vec<u16>,
        records: Vec<IndexedDBRecord>,
    ) -> ErrorResult {
        let global = self.global();
        let mut entries = Vec::with_capacity(records.len());
        for record in records {
            rooted!(&in(cx) let mut value = UndefinedValue());
            let data = super::decode_record(&record.value).map_err(|_| Error::Data(None))?;
            structuredclone::read(cx, &global, data, value.handle_mut())?;
            entries.push((record.primary_key, self.extract_keys(cx, value.handle())?));
        }
        let transaction = self.object_store.transaction();
        let target = Trusted::new(&*transaction);
        let tasks = global
            .task_manager()
            .database_access_task_source()
            .to_sendable();
        let callback = GenericCallback::new(
            move |reply: Result<BackendResult<CreateObjectResult>, SendError>| {
                let target = target.clone();
                tasks.queue(task!(index_ready: move |cx| {
                    let result = match reply {
                        Ok(Ok(CreateObjectResult::Created)) => Ok(()),
                        Ok(Ok(CreateObjectResult::AlreadyExists)) => Err(Error::Constraint(None)),
                        _ => Err(Error::Operation(None)),
                    };
                    target.root().finish_index(cx, result);
                }));
            },
        )
        .map_err(|_| Error::Operation(None))?;
        global
            .storage_threads()
            .send(IndexedDBThreadMsg::AsyncSchemaOperation {
                origin: global.origin().immutable().clone(),
                database_name: transaction.get_db_name().to_string(),
                store_name,
                transaction_serial_number: transaction.get_serial_number(),
                operation: AsyncSchemaOperation::CreateIndex {
                    callback,
                    index_name,
                    key_path: self.key_path.clone().into(),
                    unique: self.unique,
                    multi_entry: self.multi_entry,
                    entries,
                },
            })
            .map_err(|_| Error::Operation(None))
    }

    pub(crate) fn extract_keys(
        &self,
        cx: &mut JSContext,
        value: HandleValue,
    ) -> Fallible<Vec<IndexedDBKeyType>> {
        Ok(
            match extract_key(cx, value, &self.key_path, Some(self.multi_entry))? {
                ExtractionResult::Key(IndexedDBKeyType::Array(keys)) if self.multi_entry => keys,
                ExtractionResult::Key(key) => vec![key],
                ExtractionResult::Failure | ExtractionResult::Invalid => vec![],
            },
        )
    }

    // SQLite stores structured clones keyed by primary key. Only the script realm
    // can evaluate a key path on that clone. Project the transaction snapshot
    // before applying index ranges, ordering, and limits.
    pub(crate) fn records<'a>(
        &self,
        cx: &mut JSContext,
        records: &'a [IndexedDBRecord],
        range: &IndexedDBKeyRange,
    ) -> Fallible<Vec<RecordView<'a>>> {
        let global = self.global();
        let mut rows = vec![];
        for record in records {
            rooted!(&in(cx) let mut value = UndefinedValue());
            let data = super::decode_record(&record.value).map_err(|_| Error::Data(None))?;
            structuredclone::read(cx, &global, data, value.handle_mut())?;
            for key in self.extract_keys(cx, value.handle())? {
                if range.contains(&key) {
                    rows.push(RecordView {
                        key,
                        primary_key: record.primary_key.clone(),
                        value: &record.value,
                    });
                }
            }
        }
        rows.sort_by(|left, right| {
            (&left.key, &left.primary_key)
                .partial_cmp(&(&right.key, &right.primary_key))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(rows)
    }

    fn read(
        &self,
        cx: &mut JSContext,
        query: HandleValue,
        limit: Option<u32>,
        kind: ReadKind,
    ) -> Fallible<DomRoot<IDBRequest>> {
        self.verify_not_deleted()?;
        self.object_store.check_transaction_active()?;
        let range = convert_value_to_key_range(
            cx,
            query,
            Some(matches!(kind, ReadKind::Value | ReadKind::Key)),
        )?;
        let read = IndexRead {
            index: Trusted::new(self),
            range: range.clone(),
            limit,
            kind,
        };
        IDBRequest::execute_async(
            cx,
            &self.object_store,
            |callback| {
                AsyncOperation::ReadOnly(AsyncReadOnlyOperation::ReadIndex {
                    callback,
                    name: Self::name_units(&self.Name()),
                    kind,
                    range,
                    limit,
                })
            },
            None,
            Some(RecordQuery::Index(read)),
        )
        .inspect(|request| request.set_index_source(self))
    }

    pub(crate) fn object_store(&self) -> DomRoot<IDBObjectStore> {
        DomRoot::from_ref(&self.object_store)
    }

    pub(crate) fn name_units(name: &TracedDOMString) -> Vec<u16> {
        name.unpaired_code_units().map_or_else(
            || name.str().encode_utf16().collect(),
            |units| units.into_vec(),
        )
    }

    pub(crate) fn restore_name(&self, name: &[u16]) {
        *self.name.borrow_mut() = DOMString::from_code_units(name).traced();
    }

    pub(crate) fn verify_not_deleted(&self) -> ErrorResult {
        let stored_name = self.name.borrow().clone().root();
        let transaction = self.object_store.transaction();
        if !self.object_store.owns_index(&stored_name, self)
            || !transaction
                .get_db()
                .object_store_exists(&self.object_store.get_name())
        {
            return Err(Error::InvalidState(Some(
                "Index or its object store has been deleted".to_owned(),
            )));
        }
        Ok(())
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-opencursor>
    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-openkeycursor>
    fn open_cursor(
        &self,
        cx: &mut JSContext,
        query: HandleValue,
        direction: IDBCursorDirection,
        key_only: bool,
    ) -> Fallible<DomRoot<IDBRequest>> {
        // Step 1. Let transaction be this’s object store's transaction.
        let transaction = self.object_store.transaction();

        // Step 2. If index or its object store has been deleted, throw an "InvalidStateError" DOMException.
        self.verify_not_deleted()?;

        // Step 3. If transaction is not active, throw a "TransactionInactiveError" DOMException.
        if !transaction.is_active() || !transaction.is_usable() {
            return Err(Error::TransactionInactive(Some(
                "Transaction is not active".to_owned(),
            )));
        }

        // Step 4. Let range be the result of running the steps to convert a value to a key range with query.
        let range = convert_value_to_key_range(cx, query, Some(false))?;

        // Step 5. Let cursor be a new cursor with transaction, direction, source: Index, range.
        let cursor = if key_only {
            IDBCursor::new(
                cx,
                &self.global(),
                &transaction,
                direction,
                false,
                ObjectStoreOrIndex::Index(Dom::from_ref(self)),
                range.clone(),
                key_only,
            )
        } else {
            DomRoot::upcast(IDBCursorWithValue::new(
                cx,
                &self.global(),
                &transaction,
                direction,
                false,
                ObjectStoreOrIndex::Index(Dom::from_ref(self)),
                range.clone(),
                key_only,
            ))
        };

        // Step 6. Asynchronously execute a request with iteration_param.
        let iteration_param = IterationParam {
            cursor: Trusted::new(&cursor),
            key: None,
            primary_key: None,
            count: None,
        };

        IDBRequest::execute_async(
            cx,
            &self.object_store,
            |callback| {
                AsyncOperation::ReadOnly(AsyncReadOnlyOperation::Iterate {
                    callback,
                    key_range: IndexedDBKeyRange::default(),
                })
            },
            None,
            Some(RecordQuery::Cursor(iteration_param)),
        )
        .inspect(|request| {
            request.set_index_source(self);
            cursor.set_request(request);
        })
    }
}

impl IDBIndexMethods<crate::DomTypeHolder> for IDBIndex {
    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-get>
    fn Get(&self, cx: &mut JSContext, query: HandleValue) -> Fallible<DomRoot<IDBRequest>> {
        self.read(cx, query, None, ReadKind::Value)
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-getkey>
    fn GetKey(&self, cx: &mut JSContext, query: HandleValue) -> Fallible<DomRoot<IDBRequest>> {
        self.read(cx, query, None, ReadKind::Key)
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-getall>
    fn GetAll(
        &self,
        cx: &mut JSContext,
        query: HandleValue,
        count: Option<u32>,
    ) -> Fallible<DomRoot<IDBRequest>> {
        self.read(cx, query, count, ReadKind::Values)
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-getallkeys>
    fn GetAllKeys(
        &self,
        cx: &mut JSContext,
        query: HandleValue,
        count: Option<u32>,
    ) -> Fallible<DomRoot<IDBRequest>> {
        self.read(cx, query, count, ReadKind::Keys)
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-count>
    fn Count(&self, cx: &mut JSContext, query: HandleValue) -> Fallible<DomRoot<IDBRequest>> {
        self.read(cx, query, None, ReadKind::Count)
    }

    /// <https://www.w3.org/TR/IndexedDB/#dom-idbindex-name>
    fn Name(&self) -> DOMString {
        self.name.borrow().clone().root()
    }

    /// <https://www.w3.org/TR/IndexedDB/#ref-for-dom-idbindex-name%E2%91%A2>
    fn SetName(&self, name: DOMString) -> ErrorResult {
        // Step 1: Let name be the given value.
        // Step 2: Let transaction be this’s transaction.
        let transaction = self.object_store.transaction();

        // Step 3: Let index be this’s index.
        // We do not have an explicit object representing the underlying index.

        // Step 4: If transaction is not an upgrade transaction, throw an "InvalidStateError" DOMException.
        if transaction.get_mode() != IDBTransactionMode::Versionchange {
            return Err(Error::InvalidState(Some(
                "Transaction is not an upgrade transaction".to_owned(),
            )));
        }

        // Step 5: If transaction’s state is not active, then throw a "TransactionInactiveError" DOMException.
        if !transaction.is_active() {
            return Err(Error::TransactionInactive(Some(
                "Transaction is not active while updating index name".to_owned(),
            )));
        }

        // Step 6: If index or index’s object store has been deleted, throw an "InvalidStateError" DOMException.
        let mut stored_name = self.name.borrow_mut();
        if !self.object_store.owns_index(&stored_name, self)
            || !transaction
                .get_db()
                .object_store_exists(&self.object_store.get_name())
        {
            return Err(Error::InvalidState(Some(
                "Index or its object store has been deleted".to_owned(),
            )));
        }

        // Step 7: If index’s name is equal to name, terminate these steps.
        if Self::name_units(&stored_name) == Self::name_units(&name) {
            return Ok(());
        }

        // Step 8: If an index named name already exists in index’s object store, throw a "ConstraintError" DOMException.
        if self.object_store.has_index(&name) {
            return Err(Error::Constraint(Some(
                "An index with the given name already exists".to_owned(),
            )));
        }

        // Step 9: Set index’s name to name.
        self.object_store.rename_index(&stored_name, &name);

        // Step 10: Set this’s name to name.
        *stored_name = name.traced();
        Ok(())
    }

    /// <https://www.w3.org/TR/IndexedDB/#dom-idbindex-objectstore>
    fn ObjectStore(&self) -> DomRoot<IDBObjectStore> {
        self.object_store.as_rooted()
    }

    /// <https://www.w3.org/TR/IndexedDB/#dom-idbindex-multientry>
    fn MultiEntry(&self) -> bool {
        self.multi_entry
    }

    /// <https://www.w3.org/TR/IndexedDB/#dom-idbindex-unique>
    fn Unique(&self) -> bool {
        self.unique
    }

    /// <https://www.w3.org/TR/IndexedDB/#dom-idbindex-keypath>
    fn KeyPath(&self, cx: &mut JSContext, mut retval: MutableHandleValue) {
        if self.cached_key_path.get().is_undefined() {
            match &self.key_path {
                KeyPath::String(string) => string.to_jsval(cx, retval.reborrow()),
                KeyPath::StringSequence(sequence) => sequence.to_jsval(cx, retval.reborrow()),
            }
            self.cached_key_path.set(retval.get());
        } else {
            retval.set(self.cached_key_path.get());
        }
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-opencursor>
    fn OpenCursor(
        &self,
        cx: &mut JSContext,
        query: HandleValue,
        direction: IDBCursorDirection,
    ) -> Fallible<DomRoot<IDBRequest>> {
        self.open_cursor(cx, query, direction, false)
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-openkeycursor>
    fn OpenKeyCursor(
        &self,
        cx: &mut JSContext,
        query: HandleValue,
        direction: IDBCursorDirection,
    ) -> Fallible<DomRoot<IDBRequest>> {
        self.open_cursor(cx, query, direction, true)
    }
}
