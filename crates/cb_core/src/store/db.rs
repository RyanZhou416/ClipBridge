use std::any::Any;
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::JoinHandle;

use parking_lot::{Condvar, Mutex};
use rusqlite::{params, Connection, Transaction, TransactionBehavior};

use crate::api::error::CoreError;
use crate::store::schema;

pub const ACCOUNT_UID_KEY: &str = "account.uid";
pub const ACCOUNT_KEY_EPOCH_KEY: &str = "account.key_epoch";
pub const ACCOUNT_ARK_VERSION_KEY: &str = "account.ark_version";
pub const ACCOUNT_CREATED_MS_KEY: &str = "account.created_ms";
pub const ACCOUNT_RECOVERY_PUB_KEY: &str = "account.recovery_pub_key";

const RESERVED_POLICY_PREFIX: &str = "account.";
const READ_POOL_SIZE: usize = 2;
const WRITER_QUEUE_CAPACITY: usize = 256;
const WRITER_THREAD_NAME: &str = "cb-state-writer";
const ACCOUNT_META_SQL: &str =
	"SELECT key, value_json FROM profile_policy WHERE substr(key, 1, 8) = 'account.'";
const POLICY_SQL: &str =
	"SELECT key, value_json FROM profile_policy WHERE substr(key, 1, 8) <> 'account.' ORDER BY key ASC";
const SPACES_SQL: &str = "SELECT space_id, name, space_epoch, space_key_id, \
	 wrapped_by_account, wrapped_by_recovery, created_ms, updated_ms FROM spaces \
	 ORDER BY created_ms ASC, space_id ASC";
const UPDATE_SPACE_SQL: &str =
	"UPDATE spaces SET wrapped_by_account = ?1, updated_ms = ?2 WHERE space_id = ?3";

type Tx<'a> = Transaction<'a>;

pub fn is_reserved_policy_key(key: &str) -> bool {
	key.starts_with(RESERVED_POLICY_PREFIX)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceRow {
	pub space_id: String,
	pub name: String,
	pub space_epoch: u64,
	pub space_key_id: [u8; 16],
	pub wrapped_by_account: [u8; 73],
	pub wrapped_by_recovery: [u8; 105],
	pub created_ms: i64,
	pub updated_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountMeta {
	pub account_uid: String,
	pub key_epoch: u64,
	pub ark_version: u32,
	pub created_ms: i64,
	pub recovery_pub_key_hex: String,
}

type WriterFunc =
	Box<dyn FnOnce(&mut Connection) -> Result<Box<dyn Any + Send>, CoreError> + Send + 'static>;
type WriterReply = SyncSender<Result<Box<dyn Any + Send>, CoreError>>;

struct WriterJob {
	func: WriterFunc,
	reply: WriterReply,
}

fn writer_loop(mut conn: Connection, receiver: Receiver<WriterJob>) {
	while let Ok(job) = receiver.recv() {
		let WriterJob { func, reply } = job;
		let result = func(&mut conn);
		let _ = reply.send(result);
	}
}

struct ReadPoolState {
	connections: Vec<Connection>,
	closed: bool,
}

struct ReadPool {
	state: Mutex<ReadPoolState>,
	available: Condvar,
}

impl ReadPool {
	fn new(connections: Vec<Connection>) -> Self {
		Self {
			state: Mutex::new(ReadPoolState {
				connections,
				closed: false,
			}),
			available: Condvar::new(),
		}
	}

	fn acquire(&self) -> Result<Connection, CoreError> {
		let mut guard = self.state.lock();
		while guard.connections.is_empty() && !guard.closed {
			self.available.wait(&mut guard);
		}
		if guard.closed {
			return Err(CoreError::ShuttingDown);
		}
		Ok(guard.connections.pop().expect("read pool is never empty"))
	}

	fn release(&self, conn: Connection) {
		let mut guard = self.state.lock();
		if guard.closed {
			drop(conn);
		} else {
			guard.connections.push(conn);
			self.available.notify_one();
		}
	}

	fn close(&self) {
		let dropped = {
			let mut guard = self.state.lock();
			guard.closed = true;
			std::mem::take(&mut guard.connections)
		};
		drop(dropped);
		self.available.notify_all();
	}
}

/// `state.db` handle: one dedicated writer thread plus a small read-only pool.
pub struct StateDb {
	writer_tx: Mutex<Option<SyncSender<WriterJob>>>,
	writer_thread: Mutex<Option<JoinHandle<()>>>,
	readers: ReadPool,
}

impl StateDb {
	pub fn open(db_path: &Path) -> Result<Self, CoreError> {
		let writer_conn = schema::open_writer_connection(db_path)?;
		let mut readers = Vec::with_capacity(READ_POOL_SIZE);
		for _ in 0..READ_POOL_SIZE {
			readers.push(schema::open_readonly_connection(db_path)?);
		}
		let (sender, receiver) = mpsc::sync_channel::<WriterJob>(WRITER_QUEUE_CAPACITY);
		let thread = std::thread::Builder::new()
			.name(WRITER_THREAD_NAME.to_owned())
			.spawn(move || writer_loop(writer_conn, receiver))
			.map_err(|error| CoreError::io("spawn state.db writer thread", error))?;
		Ok(Self {
			writer_tx: Mutex::new(Some(sender)),
			writer_thread: Mutex::new(Some(thread)),
			readers: ReadPool::new(readers),
		})
	}

	pub fn bootstrap_profile(
		&self,
		meta: &AccountMeta,
		default_space: &SpaceRow,
		policy_kvs: &[(String, String)],
		now_ms: i64,
	) -> Result<(), CoreError> {
		if let Some((key, _)) = policy_kvs
			.iter()
			.find(|(key, _)| is_reserved_policy_key(key))
		{
			return Err(CoreError::PolicyDenied {
				reason: format!("policy key {key} is reserved for the identity module"),
			});
		}
		let mut kvs = Vec::with_capacity(5 + policy_kvs.len());
		kvs.push((ACCOUNT_UID_KEY.to_owned(), json_text(&meta.account_uid)?));
		kvs.push((ACCOUNT_KEY_EPOCH_KEY.to_owned(), meta.key_epoch.to_string()));
		kvs.push((
			ACCOUNT_ARK_VERSION_KEY.to_owned(),
			meta.ark_version.to_string(),
		));
		kvs.push((
			ACCOUNT_CREATED_MS_KEY.to_owned(),
			meta.created_ms.to_string(),
		));
		kvs.push((
			ACCOUNT_RECOVERY_PUB_KEY.to_owned(),
			json_text(&meta.recovery_pub_key_hex)?,
		));
		kvs.extend(policy_kvs.iter().cloned());
		let space = default_space.clone();
		self.submit(move |conn| {
			let tx = begin_write(conn, "bootstrap profile")?;
			tx.execute(
				"INSERT INTO spaces (space_id, name, space_epoch, space_key_id, \
				 wrapped_by_account, wrapped_by_recovery, created_ms, updated_ms) \
				 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
				params![
					space.space_id,
					space.name,
					space.space_epoch as i64,
					space.space_key_id.as_slice(),
					space.wrapped_by_account.as_slice(),
					space.wrapped_by_recovery.as_slice(),
					space.created_ms,
					space.updated_ms,
				],
			)
			.map_err(|error| db_error("insert default space", error))?;
			for (key, value) in &kvs {
				upsert_policy_kv(&tx, key, value, now_ms)?;
			}
			commit(tx, "bootstrap profile")
		})
	}

	pub fn load_account_meta(&self) -> Result<AccountMeta, CoreError> {
		self.with_reader(|conn| {
			let tx = begin_read(conn, "account meta")?;
			let values: HashMap<String, String> =
				query_pairs(&tx, ACCOUNT_META_SQL, "account meta")?
					.into_iter()
					.collect();
			Ok(AccountMeta {
				account_uid: required_json(&values, ACCOUNT_UID_KEY)?,
				key_epoch: required_json(&values, ACCOUNT_KEY_EPOCH_KEY)?,
				ark_version: required_json(&values, ACCOUNT_ARK_VERSION_KEY)?,
				created_ms: required_json(&values, ACCOUNT_CREATED_MS_KEY)?,
				recovery_pub_key_hex: required_json(&values, ACCOUNT_RECOVERY_PUB_KEY)?,
			})
		})
	}

	pub fn load_spaces(&self) -> Result<Vec<SpaceRow>, CoreError> {
		self.with_reader(|conn| {
			let tx = begin_read(conn, "spaces")?;
			let mut stmt = tx
				.prepare(SPACES_SQL)
				.map_err(|error| db_error("prepare spaces read", error))?;
			let rows = stmt
				.query_map([], |row| {
					Ok((
						row.get::<_, String>(0)?,
						row.get::<_, String>(1)?,
						row.get::<_, i64>(2)?,
						row.get::<_, Vec<u8>>(3)?,
						row.get::<_, Vec<u8>>(4)?,
						row.get::<_, Vec<u8>>(5)?,
						row.get::<_, i64>(6)?,
						row.get::<_, i64>(7)?,
					))
				})
				.map_err(|error| db_error("query spaces", error))?;
			let mut spaces = Vec::new();
			for row in rows {
				let raw = row.map_err(|error| db_error("read space row", error))?;
				spaces.push(SpaceRow {
					space_id: raw.0,
					name: raw.1,
					space_epoch: u64::try_from(raw.2).map_err(|_| CoreError::CorruptData {
						reason: "state.db spaces.space_epoch is negative".to_owned(),
					})?,
					space_key_id: fixed_array(raw.3, "spaces.space_key_id")?,
					wrapped_by_account: fixed_array(raw.4, "spaces.wrapped_by_account")?,
					wrapped_by_recovery: fixed_array(raw.5, "spaces.wrapped_by_recovery")?,
					created_ms: raw.6,
					updated_ms: raw.7,
				});
			}
			Ok(spaces)
		})
	}

	/// Produce a consistent online SQLite snapshot at `dest` using a read-pool
	/// connection so foreground writers are not blocked by long file copies.
	pub fn backup_to_file(&self, dest: &Path) -> Result<(), CoreError> {
		let reader = self.readers.acquire()?;
		let result = (|| -> Result<(), CoreError> {
			let mut dst =
				Connection::open(dest).map_err(|error| db_error("open backup dst", error))?;
			let backup = rusqlite::backup::Backup::new(&reader, &mut dst)
				.map_err(|error| db_error("init online backup", error))?;
			backup
				.run_to_completion(256, std::time::Duration::from_millis(5), None)
				.map_err(|error| db_error("run online backup", error))?;
			Ok(())
		})();
		self.readers.release(reader);
		result
	}

	pub fn rewrap_spaces_account(
		&self,
		new_key_epoch: u64,
		ark_version: u32,
		updates: &[(String, [u8; 73])],
		now_ms: i64,
	) -> Result<u32, CoreError> {
		let updates = updates.to_vec();
		self.submit(move |conn| {
			let tx = begin_write(conn, "rewrap spaces")?;
			let mut affected: usize = 0;
			for (space_id, wrapped) in &updates {
				let changed = tx
					.execute(
						UPDATE_SPACE_SQL,
						params![wrapped.as_slice(), now_ms, space_id],
					)
					.map_err(|error| db_error("rewrap space key", error))?;
				if changed == 0 {
					return Err(CoreError::NotFound {
						reason: format!("space {space_id} is not present in state.db"),
					});
				}
				affected += changed;
			}
			let epoch = new_key_epoch.to_string();
			upsert_policy_kv(&tx, ACCOUNT_KEY_EPOCH_KEY, &epoch, now_ms)?;
			let ark = ark_version.to_string();
			upsert_policy_kv(&tx, ACCOUNT_ARK_VERSION_KEY, &ark, now_ms)?;
			commit(tx, "rewrap spaces")?;
			u32::try_from(affected).map_err(|_| CoreError::Internal {
				reason: "rewrap affected too many rows".to_owned(),
			})
		})
	}

	pub fn load_policy_kvs(&self) -> Result<Vec<(String, String)>, CoreError> {
		self.with_reader(|conn| {
			let tx = begin_read(conn, "policy")?;
			query_pairs(&tx, POLICY_SQL, "policy")
		})
	}

	pub fn write_policy_kvs(&self, kvs: &[(String, String)], now_ms: i64) -> Result<(), CoreError> {
		if let Some((key, _)) = kvs.iter().find(|(key, _)| is_reserved_policy_key(key)) {
			return Err(CoreError::PolicyDenied {
				reason: format!("policy key {key} is reserved for the identity module"),
			});
		}
		if kvs.is_empty() {
			return Ok(());
		}
		let kvs = kvs.to_vec();
		self.submit(move |conn| {
			let tx = begin_write(conn, "policy")?;
			for (key, value) in &kvs {
				upsert_policy_kv(&tx, key, value, now_ms)?;
			}
			commit(tx, "policy")
		})
	}

	pub fn verify_fts_integrity(&self) -> Result<(), CoreError> {
		self.submit(|conn| {
			conn.execute_batch(
				"INSERT INTO clipboard_items_fts(clipboard_items_fts) VALUES('integrity-check');",
			)
			.map_err(|error| db_error("verify FTS integrity", error))
		})
	}

	pub fn shutdown(&self) {
		drop(self.writer_tx.lock().take());
		let thread = self.writer_thread.lock().take();
		if let Some(thread) = thread {
			let _ = thread.join();
		}
		self.readers.close();
	}

	/// Run `f` inside one `BEGIN IMMEDIATE` write transaction on the single
	/// writer thread. Commits only when `f` returns `Ok`; any error rolls the
	/// whole transaction back, so the multi-table invariants of §4.7.4 stay
	/// atomic.
	pub fn run_write_tx<T, F>(&self, f: F) -> Result<T, CoreError>
	where
		T: Send + 'static,
		F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, CoreError> + Send + 'static,
	{
		self.submit(move |conn| {
			let tx = begin_write(conn, "command")?;
			let value = f(&tx)?;
			commit(tx, "command")?;
			Ok(value)
		})
	}

	/// Run `f` inside one `BEGIN DEFERRED` snapshot on a pooled read-only
	/// connection. The connection is always returned to the pool and the read
	/// transaction is rolled back when the snapshot is dropped.
	pub fn run_read_tx<T, F>(&self, f: F) -> Result<T, CoreError>
	where
		F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, CoreError>,
	{
		self.with_reader(|conn| {
			let tx = begin_read(conn, "command")?;
			let value = f(&tx)?;
			Ok(value)
		})
	}

	fn with_reader<R>(
		&self,
		func: impl FnOnce(&mut Connection) -> Result<R, CoreError>,
	) -> Result<R, CoreError> {
		let mut conn = self.readers.acquire()?;
		let result = func(&mut conn);
		self.readers.release(conn);
		result
	}

	fn submit<R, F>(&self, func: F) -> Result<R, CoreError>
	where
		R: Send + 'static,
		F: FnOnce(&mut Connection) -> Result<R, CoreError> + Send + 'static,
	{
		let sender = {
			let guard = self.writer_tx.lock();
			match guard.as_ref() {
				Some(sender) => sender.clone(),
				None => return Err(CoreError::ShuttingDown),
			}
		};
		let (reply_tx, reply_rx) = mpsc::sync_channel(1);
		let job = WriterJob {
			func: Box::new(move |conn| {
				func(conn).map(|value| Box::new(value) as Box<dyn Any + Send>)
			}),
			reply: reply_tx,
		};
		sender.send(job).map_err(|_| CoreError::ShuttingDown)?;
		match reply_rx.recv() {
			Ok(Ok(value)) => {
				value
					.downcast::<R>()
					.map(|boxed| *boxed)
					.map_err(|_| CoreError::Internal {
						reason: "state.db writer reply type mismatch".to_owned(),
					})
			}
			Ok(Err(error)) => Err(error),
			Err(_) => Err(CoreError::ShuttingDown),
		}
	}

	#[cfg(test)]
	pub(crate) fn test_exec(&self, sql: &str) -> Result<(), CoreError> {
		let sql = sql.to_owned();
		self.submit(move |conn| {
			let tx = begin_write(conn, "test statement")?;
			tx.execute_batch(&sql)
				.map_err(|error| db_error("run test statement", error))?;
			commit(tx, "test statement")
		})
	}

	#[cfg(test)]
	pub(crate) fn test_read_i64(&self, sql: &str) -> Result<i64, CoreError> {
		let sql = sql.to_owned();
		self.with_reader(|conn| {
			let tx = begin_read(conn, "test query")?;
			tx.query_row(&sql, [], |row| row.get::<_, i64>(0))
				.map_err(|error| db_error("run test query", error))
		})
	}
}

impl Drop for StateDb {
	fn drop(&mut self) {
		self.shutdown();
	}
}

fn begin_write<'a>(conn: &'a mut Connection, ctx: &str) -> Result<Tx<'a>, CoreError> {
	conn.transaction_with_behavior(TransactionBehavior::Immediate)
		.map_err(|error| db_error(&format!("begin {ctx} write transaction"), error))
}

fn begin_read<'a>(conn: &'a mut Connection, ctx: &str) -> Result<Tx<'a>, CoreError> {
	conn.transaction_with_behavior(TransactionBehavior::Deferred)
		.map_err(|error| db_error(&format!("begin {ctx} read transaction"), error))
}

fn commit(tx: Tx<'_>, ctx: &str) -> Result<(), CoreError> {
	tx.commit()
		.map_err(|error| db_error(&format!("commit {ctx} transaction"), error))
}

fn upsert_policy_kv(tx: &Tx<'_>, key: &str, value: &str, now_ms: i64) -> Result<(), CoreError> {
	tx.execute(
		"INSERT INTO profile_policy (key, value_json, updated_ms) VALUES (?1, ?2, ?3) \
		 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, \
		 updated_ms = excluded.updated_ms",
		params![key, value, now_ms],
	)
	.map_err(|error| db_error("upsert profile_policy", error))?;
	Ok(())
}

fn query_pairs(tx: &Tx<'_>, sql: &str, ctx: &str) -> Result<Vec<(String, String)>, CoreError> {
	let mut stmt = tx.prepare(sql).map_err(|error| db_error(ctx, error))?;
	let rows = stmt
		.query_map([], |row| {
			Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
		})
		.map_err(|error| db_error(ctx, error))?;
	let mut pairs = Vec::new();
	for row in rows {
		pairs.push(row.map_err(|error| db_error(ctx, error))?);
	}
	Ok(pairs)
}

fn required_json<T: serde::de::DeserializeOwned>(
	values: &HashMap<String, String>,
	key: &str,
) -> Result<T, CoreError> {
	let raw = values.get(key).ok_or_else(|| CoreError::NotFound {
		reason: format!("state.db is missing reserved policy key {key}"),
	})?;
	serde_json::from_str::<T>(raw).map_err(|error| CoreError::CorruptData {
		reason: format!("state.db policy key {key} has an invalid JSON value: {error}"),
	})
}

fn fixed_array<const N: usize>(bytes: Vec<u8>, field: &str) -> Result<[u8; N], CoreError> {
	bytes.try_into().map_err(|_| CoreError::CorruptData {
		reason: format!("state.db column {field} has an unexpected blob length"),
	})
}

fn json_text<T: serde::Serialize>(value: &T) -> Result<String, CoreError> {
	serde_json::to_string(value).map_err(|error| CoreError::Internal {
		reason: format!("serialize state.db value: {error}"),
	})
}

fn db_error(context: &str, error: rusqlite::Error) -> CoreError {
	CoreError::Internal {
		reason: format!("state.db {context}: {error}"),
	}
}
