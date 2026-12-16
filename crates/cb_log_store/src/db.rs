#![allow(clippy::disallowed_methods, reason = "独立日志层时钟入口（G2）")]

//! SQLite bootstrap for the independent log store: schema, WAL setup and the
//! single wall-clock entry point (`now_ms`).

use std::{
	fs,
	path::{Path, PathBuf},
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use rusqlite::{params, Connection, ErrorCode, OpenFlags};

use crate::types::LogStoreError;

pub(crate) const DB_FILE_NAME: &str = "logs.db";
pub(crate) const META_SCHEMA_VERSION: &str = "schema_version";
pub(crate) const META_DROPPED_TOTAL: &str = "dropped_total";
pub(crate) const META_FLUSH_FAILURES: &str = "flush_failures";
pub(crate) const META_LAST_WARNING_MS: &str = "last_warning_ms";

const WRITER_BUSY_TIMEOUT_MS: u64 = 5000;
const READER_BUSY_TIMEOUT_MS: u64 = 2000;

const WRITER_PRAGMAS: &str = concat!(
	"PRAGMA journal_mode = WAL; ",
	"PRAGMA synchronous = NORMAL; ",
	"PRAGMA auto_vacuum = INCREMENTAL;"
);
const READER_PRAGMAS: &str = "PRAGMA query_only = ON;";

const SCHEMA_SQL: &str = r"
CREATE TABLE IF NOT EXISTS logs (
	log_id      INTEGER PRIMARY KEY AUTOINCREMENT,
	ts_ms       INTEGER NOT NULL,
	level       INTEGER NOT NULL,
	source      INTEGER NOT NULL,
	module      TEXT NOT NULL,
	trace_id    TEXT,
	profile_id  TEXT,
	message     TEXT NOT NULL,
	fields_json TEXT
);
CREATE INDEX IF NOT EXISTS idx_logs_ts ON logs(ts_ms);
CREATE INDEX IF NOT EXISTS idx_logs_level_ts ON logs(level, ts_ms);
CREATE INDEX IF NOT EXISTS idx_logs_module_ts ON logs(module, ts_ms);
CREATE INDEX IF NOT EXISTS idx_logs_trace ON logs(trace_id);
CREATE INDEX IF NOT EXISTS idx_logs_profile_ts ON logs(profile_id, ts_ms);
CREATE TABLE IF NOT EXISTS log_meta (
	key   TEXT NOT NULL PRIMARY KEY,
	value TEXT NOT NULL
);
";

/// Current wall-clock time in milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> i64 {
	match SystemTime::now().duration_since(UNIX_EPOCH) {
		Ok(duration) => i64::try_from(duration.as_millis()).unwrap_or(i64::MAX),
		Err(_) => 0,
	}
}

/// Maps a SQLite error into the UniFFI error surface.
pub(crate) fn db_error(err: rusqlite::Error) -> LogStoreError {
	LogStoreError::Db {
		reason: err.to_string(),
	}
}

/// Path of a SQLite sidecar file (`-wal`, `-shm`, ...) next to `db_path`.
pub(crate) fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
	let mut os_path = db_path.as_os_str().to_os_string();
	os_path.push(suffix);
	PathBuf::from(os_path)
}

/// Opens (or creates) `<log_dir>/logs.db` for the single writer connection.
///
/// A corrupt database is isolated as `logs.db.corrupt.<ts>` (together with its
/// WAL/SHM sidecars) and an empty database is rebuilt, so a broken log file can
/// never fail Core startup.
pub(crate) fn open_writer_db(log_dir: &Path) -> Result<(Connection, PathBuf), LogStoreError> {
	if let Err(err) = fs::create_dir_all(log_dir) {
		return Err(LogStoreError::Io {
			reason: format!("create log dir {}: {err}", log_dir.display()),
		});
	}
	let db_path = log_dir.join(DB_FILE_NAME);
	match init_writer(&db_path) {
		Ok(conn) => Ok((conn, db_path)),
		Err(err) if is_corruption(&err) => {
			isolate_corrupt_db(&db_path)?;
			let conn = init_writer(&db_path).map_err(db_error)?;
			Ok((conn, db_path))
		}
		Err(err) => Err(db_error(err)),
	}
}

/// Opens a read-only connection used for queries and statistics.
pub(crate) fn open_reader_db(db_path: &Path) -> Result<Connection, LogStoreError> {
	let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
	let conn = Connection::open_with_flags(db_path, flags).map_err(db_error)?;
	conn.execute_batch(READER_PRAGMAS).map_err(db_error)?;
	conn.busy_timeout(Duration::from_millis(READER_BUSY_TIMEOUT_MS))
		.map_err(db_error)?;
	Ok(conn)
}

fn init_writer(db_path: &Path) -> rusqlite::Result<Connection> {
	let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
		| OpenFlags::SQLITE_OPEN_CREATE
		| OpenFlags::SQLITE_OPEN_NO_MUTEX;
	let conn = Connection::open_with_flags(db_path, flags)?;
	conn.execute_batch(WRITER_PRAGMAS)?;
	conn.busy_timeout(Duration::from_millis(WRITER_BUSY_TIMEOUT_MS))?;
	conn.execute_batch(SCHEMA_SQL)?;
	conn.execute_batch("PRAGMA user_version = 1;")?;
	seed_meta(&conn)?;
	Ok(conn)
}

fn seed_meta(conn: &Connection) -> rusqlite::Result<()> {
	for (key, value) in [
		(META_SCHEMA_VERSION, "1"),
		(META_DROPPED_TOTAL, "0"),
		(META_FLUSH_FAILURES, "0"),
	] {
		conn.execute(
			"INSERT OR IGNORE INTO log_meta(key, value) VALUES (?1, ?2)",
			params![key, value],
		)?;
	}
	Ok(())
}

fn is_corruption(err: &rusqlite::Error) -> bool {
	if let rusqlite::Error::SqliteFailure(inner, _) = err {
		return matches!(
			inner.code,
			ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase
		);
	}
	false
}

fn isolate_corrupt_db(db_path: &Path) -> Result<(), LogStoreError> {
	let base_name = db_path
		.file_name()
		.and_then(|name| name.to_str())
		.unwrap_or(DB_FILE_NAME);
	let directory = db_path.parent().unwrap_or_else(|| Path::new("."));
	let corrupt_name = format!("{base_name}.corrupt.{}", now_ms());
	rename_if_exists(db_path, &directory.join(&corrupt_name))?;
	for suffix in ["-wal", "-shm"] {
		let target = directory.join(format!("{corrupt_name}{suffix}"));
		rename_if_exists(&sidecar_path(db_path, suffix), &target)?;
	}
	Ok(())
}

fn rename_if_exists(from: &Path, to: &Path) -> Result<(), LogStoreError> {
	match fs::rename(from, to) {
		Ok(()) => Ok(()),
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
		Err(err) => Err(LogStoreError::Io {
			reason: format!("isolate {}: {err}", from.display()),
		}),
	}
}
