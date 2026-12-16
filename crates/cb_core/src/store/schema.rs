use std::path::Path;

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use crate::api::error::CoreError;

/// Schema version stored in `PRAGMA user_version`.
pub const STATE_DB_USER_VERSION: i32 = 1;

const WRITER_PRAGMAS: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA cache_size = -16000;
PRAGMA mmap_size = 67108864;
PRAGMA temp_store = MEMORY;
PRAGMA wal_autocheckpoint = 4000;
";

const READONLY_PRAGMAS: &str = "
PRAGMA query_only = ON;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA cache_size = -16000;
PRAGMA mmap_size = 67108864;
PRAGMA temp_store = MEMORY;
";

/// Complete schema for a new Profile (`PRAGMA user_version = 1`).
///
/// Statement order is part of the schema: tables first, then their indexes,
/// then the FTS5 virtual table and its three synchronization triggers.
pub const SCHEMA_SQL: &str = r#"
CREATE TABLE spaces (
  space_id                     TEXT NOT NULL PRIMARY KEY CHECK(length(space_id) BETWEEN 1 AND 64),
  name                         TEXT NOT NULL,
  space_epoch                  INTEGER NOT NULL CHECK(space_epoch >= 0),
  space_key_id                 BLOB NOT NULL CHECK(length(space_key_id) = 16),
  wrapped_by_account           BLOB NOT NULL CHECK(length(wrapped_by_account) = 73),
  wrapped_by_recovery          BLOB NOT NULL CHECK(length(wrapped_by_recovery) = 105),
  created_ms                   INTEGER NOT NULL,
  updated_ms                   INTEGER NOT NULL
);

CREATE TABLE blobs (
  blake3_hex        TEXT NOT NULL PRIMARY KEY CHECK(length(blake3_hex) = 64),
  size_bytes        INTEGER NOT NULL CHECK(size_bytes >= 0),
  origin            TEXT NOT NULL CHECK(origin IN ('local_source','remote_cache')),
  state             TEXT NOT NULL CHECK(state IN ('missing','partial','complete')),
  durable           INTEGER NOT NULL DEFAULT 0 CHECK(durable IN (0,1)),
  ref_count         INTEGER NOT NULL DEFAULT 0 CHECK(ref_count >= 0),
  pending_gc        INTEGER NOT NULL DEFAULT 0 CHECK(pending_gc IN (0,1)),
  last_access_ms    INTEGER NOT NULL,
  created_ms        INTEGER NOT NULL,
  verified_groups   BLOB
);
CREATE INDEX idx_blobs_origin_state ON blobs(origin, state);
CREATE INDEX idx_blobs_last_access  ON blobs(last_access_ms);
CREATE INDEX idx_blobs_pending_gc   ON blobs(pending_gc) WHERE pending_gc = 1;

CREATE TABLE clipboard_items (
  seq_id                   INTEGER PRIMARY KEY AUTOINCREMENT,
  item_id                  TEXT NOT NULL UNIQUE CHECK(length(item_id) = 36),
  space_id                 TEXT NOT NULL DEFAULT 'default' REFERENCES spaces(space_id),
  kind                     TEXT NOT NULL CHECK(kind IN ('text','rich_text','image','file_list')),
  origin_device_id         TEXT NOT NULL CHECK(length(origin_device_id) = 64),
  sort_ts_ms               INTEGER NOT NULL,
  total_bytes              INTEGER NOT NULL DEFAULT 0 CHECK(total_bytes >= 0),
  preview_text             TEXT,
  preview_thumb_hash       TEXT,
  pinned                   INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
  pin_hlc_ts_ms            INTEGER NOT NULL DEFAULT 0,
  pin_hlc_counter          INTEGER NOT NULL DEFAULT 0,
  pin_origin_device_id     TEXT,
  is_deleted               INTEGER NOT NULL DEFAULT 0 CHECK(is_deleted IN (0,1)),
  delete_hlc_ts_ms         INTEGER NOT NULL DEFAULT 0,
  delete_hlc_counter       INTEGER NOT NULL DEFAULT 0,
  delete_origin_device_id  TEXT,
  search_text              TEXT,
  created_hlc_ts_ms        INTEGER NOT NULL,
  created_hlc_counter      INTEGER NOT NULL,
  created_ms               INTEGER NOT NULL,
  updated_ms               INTEGER NOT NULL
);
CREATE INDEX idx_items_space_sort   ON clipboard_items(space_id, is_deleted, sort_ts_ms DESC, item_id DESC);
CREATE INDEX idx_items_space_pinned ON clipboard_items(space_id, pinned, sort_ts_ms DESC) WHERE is_deleted = 0;
CREATE INDEX idx_items_origin       ON clipboard_items(origin_device_id);
CREATE INDEX idx_items_tombstone    ON clipboard_items(is_deleted, delete_hlc_ts_ms) WHERE is_deleted = 1;

CREATE TABLE item_representations (
  item_id       TEXT NOT NULL REFERENCES clipboard_items(item_id) ON DELETE CASCADE,
  rep_index     INTEGER NOT NULL CHECK(rep_index >= 0),
  mime          TEXT NOT NULL,
  rel_name      TEXT,
  blake3_hex    TEXT NOT NULL REFERENCES blobs(blake3_hex),
  size_bytes    INTEGER NOT NULL CHECK(size_bytes >= 0),
  PRIMARY KEY (item_id, rep_index)
);
CREATE INDEX idx_reps_blob ON item_representations(blake3_hex);

CREATE TABLE transfer_tasks (
  task_id               TEXT NOT NULL PRIMARY KEY CHECK(length(task_id) = 36),
  endpoint_id           TEXT NOT NULL CHECK(length(endpoint_id) = 64),
  direction             TEXT NOT NULL CHECK(direction IN ('outgoing','incoming')),
  state                 TEXT NOT NULL CHECK(state IN ('Queued','Running','Paused','Completed','Failed','Cancelled')),
  reason                TEXT,
  files_total           INTEGER NOT NULL CHECK(files_total >= 0),
  files_done            INTEGER NOT NULL DEFAULT 0 CHECK(files_done >= 0),
  files_failed          INTEGER NOT NULL DEFAULT 0 CHECK(files_failed >= 0),
  bytes_total           INTEGER NOT NULL DEFAULT 0 CHECK(bytes_total >= 0),
  bytes_done            INTEGER NOT NULL DEFAULT 0 CHECK(bytes_done >= 0),
  retry_count           INTEGER NOT NULL DEFAULT 0 CHECK(retry_count >= 0),
  current_transfer_id   TEXT,
  destination_root      TEXT,
  created_ts_ms         INTEGER NOT NULL,
  updated_ts_ms         INTEGER NOT NULL,
  last_error_code       TEXT,
  last_error            TEXT
);
CREATE INDEX idx_tasks_endpoint_created ON transfer_tasks(endpoint_id, created_ts_ms DESC, task_id DESC);
CREATE INDEX idx_tasks_state_created    ON transfer_tasks(state, created_ts_ms DESC);

CREATE TABLE transfer_task_files (
  task_id          TEXT NOT NULL REFERENCES transfer_tasks(task_id) ON DELETE CASCADE,
  file_index       INTEGER NOT NULL CHECK(file_index >= 0),
  rel_name         TEXT NOT NULL,
  size_bytes       INTEGER NOT NULL CHECK(size_bytes >= 0),
  blake3_hex       TEXT CHECK(blake3_hex IS NULL OR length(blake3_hex) = 64),
  state            TEXT NOT NULL CHECK(state IN ('hashing','queued','transferring','verifying','committing','committed','failed','cancelled')),
  bytes_done       INTEGER NOT NULL DEFAULT 0 CHECK(bytes_done >= 0),
  attempts         INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
  last_error_code  TEXT,
  local_path       TEXT,
  source_mtime_ms  INTEGER,
  committed_path   TEXT,
  verified_groups  BLOB,
  PRIMARY KEY (task_id, file_index)
);
CREATE INDEX idx_task_files_blake3 ON transfer_task_files(blake3_hex) WHERE blake3_hex IS NOT NULL;

CREATE TABLE trusted_peers (
  endpoint_id       TEXT NOT NULL PRIMARY KEY CHECK(length(endpoint_id) = 64),
  device_name       TEXT NOT NULL,
  trust_state       TEXT NOT NULL CHECK(trust_state IN ('pending_trust','trusted','revoked')),
  share_to          INTEGER NOT NULL DEFAULT 1 CHECK(share_to IN (0,1)),
  accept_from       INTEGER NOT NULL DEFAULT 1 CHECK(accept_from IN (0,1)),
  last_addrs_json   TEXT,
  created_ms        INTEGER NOT NULL,
  updated_ms        INTEGER NOT NULL,
  last_seen_ms      INTEGER,
  revoked_ms        INTEGER
);
CREATE INDEX idx_peers_state ON trusted_peers(trust_state, updated_ms DESC);

CREATE TABLE profile_policy (
  key         TEXT NOT NULL PRIMARY KEY,
  value_json  TEXT NOT NULL,
  updated_ms  INTEGER NOT NULL
);

CREATE TABLE oplog (
  seq                INTEGER PRIMARY KEY AUTOINCREMENT,
  op_id              TEXT UNIQUE NOT NULL,
  space_id           TEXT NOT NULL REFERENCES spaces(space_id),
  origin_device_id   TEXT NOT NULL CHECK(length(origin_device_id) = 64),
  origin_seq         INTEGER NOT NULL CHECK(origin_seq >= 1),
  entity_type        TEXT NOT NULL,
  entity_id          TEXT NOT NULL,
  hlc_ts_ms          INTEGER NOT NULL,
  hlc_counter        INTEGER NOT NULL,
  created_ms         INTEGER NOT NULL,
  payload_blob       BLOB NOT NULL,
  UNIQUE(space_id, origin_device_id, origin_seq),
  UNIQUE(origin_device_id, hlc_ts_ms, hlc_counter)
);
CREATE INDEX idx_oplog_space_origin_seq ON oplog(space_id, origin_device_id, origin_seq);
CREATE INDEX idx_oplog_space_origin_hlc ON oplog(space_id, origin_device_id, hlc_ts_ms, hlc_counter);
CREATE INDEX idx_oplog_space_hlc        ON oplog(space_id, hlc_ts_ms, hlc_counter);
CREATE INDEX idx_oplog_space_entity     ON oplog(space_id, entity_id);

CREATE TABLE sync_watermarks (
  space_id               TEXT NOT NULL REFERENCES spaces(space_id),
  origin_device_id       TEXT NOT NULL CHECK(length(origin_device_id) = 64),
  max_origin_seq         INTEGER NOT NULL DEFAULT 0 CHECK(max_origin_seq >= 0),
  hlc_ts_ms              INTEGER NOT NULL DEFAULT 0,
  hlc_counter            INTEGER NOT NULL DEFAULT 0,
  updated_ms             INTEGER NOT NULL,
  last_peer_endpoint_id  TEXT,
  PRIMARY KEY (space_id, origin_device_id)
);

CREATE VIRTUAL TABLE clipboard_items_fts USING fts5(
  search_text,
  content='clipboard_items',
  content_rowid='seq_id',
  tokenize='trigram case_sensitive 0'
);

CREATE TRIGGER clipboard_items_ai AFTER INSERT ON clipboard_items
WHEN new.is_deleted = 0 AND new.search_text IS NOT NULL AND new.search_text <> ''
BEGIN
  INSERT INTO clipboard_items_fts(rowid, search_text) VALUES (new.seq_id, new.search_text);
END;

CREATE TRIGGER clipboard_items_au AFTER UPDATE OF search_text, is_deleted ON clipboard_items
WHEN (old.is_deleted <> new.is_deleted)
  OR (COALESCE(old.search_text, '') <> COALESCE(new.search_text, ''))
BEGIN
  INSERT INTO clipboard_items_fts(clipboard_items_fts, rowid, search_text)
    SELECT 'delete', old.seq_id, old.search_text
     WHERE old.is_deleted = 0 AND old.search_text IS NOT NULL AND old.search_text <> '';
  INSERT INTO clipboard_items_fts(rowid, search_text)
    SELECT new.seq_id, new.search_text
     WHERE new.is_deleted = 0 AND new.search_text IS NOT NULL AND new.search_text <> '';
END;

CREATE TRIGGER clipboard_items_ad AFTER DELETE ON clipboard_items
WHEN old.is_deleted = 0 AND old.search_text IS NOT NULL AND old.search_text <> ''
BEGIN
  INSERT INTO clipboard_items_fts(clipboard_items_fts, rowid, search_text)
    VALUES ('delete', old.seq_id, old.search_text);
END;
"#;

/// Open the single writer connection for `state.db`.
///
/// A brand-new database is created with `auto_vacuum = INCREMENTAL` and WAL
/// applied before the schema transaction. An existing database must report
/// [`STATE_DB_USER_VERSION`]; any other version is rejected without touching
/// the schema.
pub fn open_writer_connection(db_path: &Path) -> Result<Connection, CoreError> {
	let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
		| OpenFlags::SQLITE_OPEN_CREATE
		| OpenFlags::SQLITE_OPEN_NO_MUTEX;
	let mut conn = Connection::open_with_flags(db_path, flags)
		.map_err(|error| db_error("open writer connection", error))?;
	let user_version = read_user_version(&conn)?;
	if user_version == 0 {
		if count_user_tables(&conn)? > 0 {
			return Err(CoreError::VersionIncompatible {
				reason: "state.db has user_version 0 but already contains schema objects"
					.to_owned(),
			});
		}
		conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")
			.map_err(|error| db_error("set auto_vacuum", error))?;
		conn.execute_batch(WRITER_PRAGMAS)
			.map_err(|error| db_error("apply writer PRAGMAs", error))?;
		create_schema(&mut conn)?;
	} else {
		if user_version != STATE_DB_USER_VERSION {
			return Err(CoreError::VersionIncompatible {
				reason: format!(
					"state.db user_version {user_version} is not supported (expected {STATE_DB_USER_VERSION})"
				),
			});
		}
		conn.execute_batch(WRITER_PRAGMAS)
			.map_err(|error| db_error("apply writer PRAGMAs", error))?;
	}
	Ok(conn)
}

/// Open one pooled read-only connection for `state.db`.
pub fn open_readonly_connection(db_path: &Path) -> Result<Connection, CoreError> {
	let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
	let conn = Connection::open_with_flags(db_path, flags)
		.map_err(|error| db_error("open read-only connection", error))?;
	conn.execute_batch(READONLY_PRAGMAS)
		.map_err(|error| db_error("apply reader PRAGMAs", error))?;
	Ok(conn)
}

fn create_schema(conn: &mut Connection) -> Result<(), CoreError> {
	let tx = conn
		.transaction_with_behavior(TransactionBehavior::Immediate)
		.map_err(|error| db_error("begin schema transaction", error))?;
	tx.execute_batch(SCHEMA_SQL)
		.map_err(|error| db_error("create schema", error))?;
	tx.execute_batch(&format!("PRAGMA user_version = {STATE_DB_USER_VERSION};"))
		.map_err(|error| db_error("set schema user_version", error))?;
	tx.commit()
		.map_err(|error| db_error("commit schema transaction", error))
}

fn read_user_version(conn: &Connection) -> Result<i32, CoreError> {
	conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))
		.map_err(|error| db_error("read schema user_version", error))
}

fn count_user_tables(conn: &Connection) -> Result<i64, CoreError> {
	conn.query_row(
		"SELECT count(*) FROM sqlite_master \
		 WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%'",
		[],
		|row| row.get::<_, i64>(0),
	)
	.map_err(|error| db_error("inspect schema objects", error))
}

fn db_error(context: &str, error: rusqlite::Error) -> CoreError {
	CoreError::Internal {
		reason: format!("state.db {context}: {error}"),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	use crate::store::db::StateDb;

	const ITEM_ID: &str = "0190b6a2-0000-7000-8000-000000000001";

	fn temp_db() -> (tempfile::TempDir, std::path::PathBuf) {
		let dir = tempfile::tempdir().expect("create temp dir");
		let path = dir.path().join("state.db");
		(dir, path)
	}

	fn fts_count(db: &StateDb, term: &str) -> i64 {
		let sql = format!(
			"SELECT count(*) FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '{term}'"
		);
		db.test_read_i64(&sql).expect("run FTS query")
	}

	fn insert_item(db: &StateDb, search_text: &str) {
		let origin = "a".repeat(64);
		let sql = format!(
			"INSERT INTO spaces (space_id, name, space_epoch, space_key_id, \
			 wrapped_by_account, wrapped_by_recovery, created_ms, updated_ms) \
			 VALUES ('default', 'Default', 0, zeroblob(16), zeroblob(73), zeroblob(105), 1, 1); \
			 INSERT INTO clipboard_items (item_id, space_id, kind, origin_device_id, \
			 sort_ts_ms, total_bytes, search_text, created_hlc_ts_ms, \
			 created_hlc_counter, created_ms, updated_ms) \
			 VALUES ('{ITEM_ID}', 'default', 'text', '{origin}', 1, 0, \
			 '{search_text}', 1, 0, 1, 1);"
		);
		db.test_exec(&sql).expect("insert clipboard item");
	}

	#[test]
	fn fts_trigram_tracks_insert_update_and_soft_delete() {
		let (_dir, path) = temp_db();
		let db = StateDb::open(&path).expect("open state db");
		assert_eq!(
			db.test_read_i64("PRAGMA user_version")
				.expect("read user_version"),
			1
		);

		insert_item(&db, "Hello ClipBridge clipboard");
		assert_eq!(fts_count(&db, "ClipBridge"), 1);

		db.test_exec(&format!(
			"UPDATE clipboard_items SET search_text = 'Updated search text' \
			 WHERE item_id = '{ITEM_ID}'"
		))
		.expect("update search_text");
		assert_eq!(fts_count(&db, "ClipBridge"), 0);
		assert_eq!(fts_count(&db, "Updated"), 1);

		db.test_exec(&format!(
			"UPDATE clipboard_items SET is_deleted = 1 WHERE item_id = '{ITEM_ID}'"
		))
		.expect("soft delete item");
		assert_eq!(fts_count(&db, "Updated"), 0);
		db.test_exec(&format!(
			"UPDATE clipboard_items SET search_text = 'Hidden again' WHERE item_id = '{ITEM_ID}'"
		))
		.expect("update tombstone search_text");
		assert_eq!(fts_count(&db, "Hidden"), 0);

		db.verify_fts_integrity().expect("verify FTS integrity");

		db.test_exec(&format!(
			"DELETE FROM clipboard_items WHERE item_id = '{ITEM_ID}'"
		))
		.expect("hard delete item");
		db.verify_fts_integrity()
			.expect("verify FTS integrity after delete");
		db.shutdown();
	}

	#[test]
	fn writer_creates_full_schema_and_sets_version() {
		let (_dir, path) = temp_db();
		let conn = open_writer_connection(&path).expect("open writer");

		let version: i32 = conn
			.query_row("PRAGMA user_version", [], |row| row.get(0))
			.expect("read user_version");
		assert_eq!(version, STATE_DB_USER_VERSION);

		let tables: i64 = conn
			.query_row(
				"SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name IN ( \
				 'spaces','blobs','clipboard_items','item_representations','transfer_tasks', \
				 'transfer_task_files','trusted_peers','profile_policy','oplog','sync_watermarks')",
				[],
				|row| row.get(0),
			)
			.expect("count tables");
		assert_eq!(tables, 10);

		let triggers: i64 = conn
			.query_row(
				"SELECT count(*) FROM sqlite_master WHERE type = 'trigger' AND name IN ( \
				 'clipboard_items_ai','clipboard_items_au','clipboard_items_ad')",
				[],
				|row| row.get(0),
			)
			.expect("count triggers");
		assert_eq!(triggers, 3);

		let fts_tables: i64 = conn
			.query_row(
				"SELECT count(*) FROM sqlite_master WHERE name = 'clipboard_items_fts'",
				[],
				|row| row.get(0),
			)
			.expect("count fts table");
		assert_eq!(fts_tables, 1);

		let auto_vacuum: i64 = conn
			.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))
			.expect("read auto_vacuum");
		assert_eq!(auto_vacuum, 2);

		let journal_mode: String = conn
			.query_row("PRAGMA journal_mode", [], |row| row.get(0))
			.expect("read journal_mode");
		assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

		drop(conn);
		let reopened = open_writer_connection(&path).expect("reopen writer");
		let version: i32 = reopened
			.query_row("PRAGMA user_version", [], |row| row.get(0))
			.expect("read user_version after reopen");
		assert_eq!(version, STATE_DB_USER_VERSION);
	}

	#[test]
	fn readonly_connection_is_query_only() {
		let (_dir, path) = temp_db();
		let _writer = open_writer_connection(&path).expect("open writer");
		let reader = open_readonly_connection(&path).expect("open reader");

		let query_only: i64 = reader
			.query_row("PRAGMA query_only", [], |row| row.get(0))
			.expect("read query_only");
		assert_eq!(query_only, 1);
		let foreign_keys: i64 = reader
			.query_row("PRAGMA foreign_keys", [], |row| row.get(0))
			.expect("read foreign_keys");
		assert_eq!(foreign_keys, 1);
		assert!(reader
			.execute_batch("CREATE TABLE forbidden (id INTEGER)")
			.is_err());
	}

	#[test]
	fn unsupported_user_version_is_rejected() {
		let (_dir, path) = temp_db();
		{
			let conn = open_writer_connection(&path).expect("open writer");
			conn.execute_batch("PRAGMA user_version = 9;")
				.expect("bump user_version");
		}
		let error = open_writer_connection(&path).expect_err("reject unknown schema version");
		assert!(
			matches!(error, CoreError::VersionIncompatible { .. }),
			"unexpected error: {error:?}"
		);
	}

	#[test]
	fn zero_version_with_existing_tables_is_rejected() {
		let (_dir, path) = temp_db();
		{
			let conn = open_writer_connection(&path).expect("open writer");
			conn.execute_batch("PRAGMA user_version = 0;")
				.expect("reset user_version");
		}
		let error = open_writer_connection(&path).expect_err("reject unversioned schema");
		assert!(
			matches!(error, CoreError::VersionIncompatible { .. }),
			"unexpected error: {error:?}"
		);
	}
}
