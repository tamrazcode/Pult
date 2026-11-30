//! Persistence layer (§5): one writable sqlite connection (bundled SQLite, WAL
//! journaling, foreign keys ON) behind a `std::sync::Mutex`, plus two read-only
//! connections for disk databases in WAL mode. Storage calls are short and
//! synchronous; the async runtime wraps them in `spawn_blocking`.
//!
//! Layout: `records` (IPC-facing structs), `migrations` (schema versions),
//! `threads` / `runs` / `events` (per-entity methods), and the `Store` handle
//! itself plus session refs and settings here.

mod compaction;
mod custom_mcp;
mod delegated_tasks;
mod events;
mod migrations;
mod projects;
mod providers;
mod queue;
pub mod records;
pub mod recovery;
mod runs;
mod secrets;
#[cfg(test)]
mod tests;
mod threads;
pub mod usage;

pub use custom_mcp::McpBinding;
pub use delegated_tasks::DelegatedTaskUpdate;
pub use providers::ProviderModelPrefs;
pub use records::{DelegatedTaskRecord, RunRecord, ThreadRecord};

use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard};

use rusqlite::{params, Connection, OpenFlags};

use crate::PultError;

/// Sqlite-backed store. Writes serialize on one mutex-guarded connection; pure
/// reads lease one of two read-only connections when the database is on disk
/// in WAL mode. `Store` is `Send + Sync` and cheap to share.
pub struct Store {
    conn: Mutex<Connection>,
    /// `None` for in-memory and non-WAL databases: reads share the writer.
    readers: Option<ReaderPool>,
    /// Install key for at-rest secrets, loaded next to the database.
    secrets: crate::mcp::secrets::Secrets,
}

impl Store {
    /// Opens (creating if missing) the database at `path`, creates parent
    /// directories, applies any pending migrations, and returns the handle.
    pub fn open(path: &Path) -> Result<Self, PultError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    PultError::store(format!("create db directory {}: {e}", parent.display()))
                })?;
            }
        }
        let conn = Connection::open(path)
            .map_err(|e| PultError::store(format!("open db at {}: {e}", path.display())))?;
        let key_dir = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty());
        Self::init(conn, crate::mcp::secrets::Secrets::load(key_dir)?)
    }

    /// Unnamed in-memory database (tests, ephemeral use). Its secrets use an
    /// in-memory key: rows vanish with the connection, as they should.
    pub fn open_in_memory() -> Result<Self, PultError> {
        let conn = Connection::open_in_memory()
            .map_err(|e| PultError::store(format!("open in-memory db: {e}")))?;
        Self::init(conn, crate::mcp::secrets::Secrets::ephemeral()?)
    }

    fn init(
        mut conn: Connection,
        secrets: crate::mcp::secrets::Secrets,
    ) -> Result<Self, PultError> {
        let journal_mode = configure(&conn)?;
        migrations::run(&mut conn)?;
        // Readers open only after the WAL migration.
        let readers = reader_pool(&conn, &journal_mode);
        Ok(Self {
            conn: Mutex::new(conn),
            readers,
            secrets,
        })
    }

    /// Runs `f` with exclusive access to the writable connection; the one
    /// lock/poison path shared by every write.
    pub(crate) fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, PultError>,
    ) -> Result<T, PultError> {
        let conn = self.lock()?;
        f(&conn)
    }

    /// Runs `f` on a leased read-only connection, or on the writer when the
    /// database has no reader pool (in-memory or non-WAL).
    pub(crate) fn with_read_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, PultError>,
    ) -> Result<T, PultError> {
        match &self.readers {
            Some(pool) => {
                let conn = pool.acquire()?;
                f(&conn)
            }
            None => self.with_conn(f),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, PultError> {
        self.conn
            .lock()
            .map_err(|_| PultError::store("store connection mutex poisoned"))
    }
}

/// Exactly two read-only connections for a file database in WAL mode. A lease
/// is exclusive for one query, then returns to the pool.
struct ReaderPool {
    idle: Mutex<Vec<Connection>>,
    returned: Condvar,
}

const READER_CONNECTIONS: usize = 2;

impl ReaderPool {
    fn open(path: &Path) -> Result<Self, PultError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut conns = Vec::with_capacity(READER_CONNECTIONS);
        for _ in 0..READER_CONNECTIONS {
            let conn = Connection::open_with_flags(path, flags).map_err(|e| {
                PultError::store(format!("open read-only db at {}: {e}", path.display()))
            })?;
            // A checkpoint can briefly hold the schema lock; wait instead of
            // failing a read.
            conn.busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|e| sql("reader busy_timeout", e))?;
            conns.push(conn);
        }
        Ok(Self {
            idle: Mutex::new(conns),
            returned: Condvar::new(),
        })
    }

    /// Waits for a free connection; the pool mutex is released before the
    /// caller runs a query.
    fn acquire(&self) -> Result<ReadConn<'_>, PultError> {
        let mut idle = self
            .idle
            .lock()
            .map_err(|_| PultError::store("store reader pool mutex poisoned"))?;
        loop {
            if let Some(conn) = idle.pop() {
                return Ok(ReadConn {
                    pool: self,
                    conn: Some(conn),
                });
            }
            idle = self
                .returned
                .wait(idle)
                .map_err(|_| PultError::store("store reader pool mutex poisoned"))?;
        }
    }

    fn release(&self, conn: Connection) {
        if let Ok(mut idle) = self.idle.lock() {
            idle.push(conn);
            self.returned.notify_one();
        }
    }
}

/// Builds the reader pool for an on-disk WAL database. In-memory databases
/// report no filename, and non-WAL databases keep the writer's single
/// connection. A reader failure never rejects a database the writer opened.
fn reader_pool(conn: &Connection, journal_mode: &str) -> Option<ReaderPool> {
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return None;
    }
    // The filename SQLite actually opened, not the caller's possibly
    // relative or URI-shaped path string.
    let path = conn
        .path()
        .filter(|path| !path.is_empty())
        .map(Path::new)?;
    match ReaderPool::open(path) {
        Ok(pool) => Some(pool),
        Err(error) => {
            tracing::warn!(target: "pult::store", error = %error,
                "read-only SQLite readers unavailable; reading through the writer");
            None
        }
    }
}

/// One leased reader; the connection returns to the pool on drop.
struct ReadConn<'a> {
    pool: &'a ReaderPool,
    conn: Option<Connection>,
}

impl std::ops::Deref for ReadConn<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.conn.as_ref().expect("reader lease holds a connection")
    }
}

impl Drop for ReadConn<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.pool.release(conn);
        }
    }
}

/// Per-connection pragmas: WAL journaling, FK enforcement (drives the thread →
/// run → event cascade deletes), and NORMAL sync (durable under WAL, much
/// faster than FULL). In-memory databases report "memory" for journal_mode;
/// that is expected and harmless. Returns the effective journal mode.
fn configure(conn: &Connection) -> Result<String, PultError> {
    // journal_mode assignment returns the effective mode; query it to consume
    // the row instead of tripping "execute returned results".
    let mode: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .map_err(|e| sql("pragma journal_mode", e))?;
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")
        .map_err(|e| sql("pragma foreign_keys/synchronous", e))?;
    // Keep the WAL from growing across sessions; truncate is cheap on open.
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    Ok(mode)
}

// ---- provider session refs --------------------------------------------------

impl Store {
    /// Remembers which remote (driver-side) session belongs to a
    /// (thread, instance) pair; a later upsert replaces the previous value.
    pub fn upsert_session_ref(
        &self,
        thread_id: &str,
        instance_id: &str,
        remote_session_id: &str,
    ) -> Result<(), PultError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO provider_session_refs (thread_id, instance_id, remote_session_id)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(thread_id, instance_id)
                 DO UPDATE SET remote_session_id = excluded.remote_session_id",
                params![thread_id, instance_id, remote_session_id],
            )
            .map_err(|e| sql("upsert_session_ref upsert", e))?;
            Ok(())
        })
    }

    /// The remote session id recorded for (thread, instance), if any.
    pub fn get_session_ref(
        &self,
        thread_id: &str,
        instance_id: &str,
    ) -> Result<Option<String>, PultError> {
        self.with_read_conn(|conn| {
            match conn.query_row(
                "SELECT remote_session_id FROM provider_session_refs
                 WHERE thread_id = ?1 AND instance_id = ?2",
                [thread_id, instance_id],
                |row| row.get(0),
            ) {
                Ok(remote) => Ok(Some(remote)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(sql("get_session_ref select", e)),
            }
        })
    }
}

// ---- settings ---------------------------------------------------------------

impl Store {
    /// Reads a JSON setting; `None` when unset.
    pub fn get_setting(&self, key: &str) -> Result<Option<serde_json::Value>, PultError> {
        self.with_read_conn(|conn| {
            match conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                row.get::<_, String>(0)
            }) {
                Ok(raw) => serde_json::from_str(&raw)
                    .map(Some)
                    .map_err(|e| PultError::store(format!("get_setting decode '{key}': {e}"))),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(sql("get_setting select", e)),
            }
        })
    }

    /// Writes a JSON setting of any shape, replacing any previous value.
    pub fn set_setting(&self, key: &str, value: &serde_json::Value) -> Result<(), PultError> {
        let raw = serde_json::to_string(value)
            .map_err(|e| PultError::store(format!("set_setting encode '{key}': {e}")))?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, raw],
            )
            .map_err(|e| sql("set_setting upsert", e))?;
            Ok(())
        })
    }

    /// Removes one setting key (thread-scoped picks on delete).
    pub fn delete_setting(&self, key: &str) -> Result<(), PultError> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM settings WHERE key = ?1", [key])
                .map_err(|e| sql("delete_setting", e))?;
            Ok(())
        })
    }
}

/// Maps a rusqlite error into `PultError::Store`, prefixed with the SQL action
/// that failed (e.g. "append_event insert").
pub(crate) fn sql(action: &str, err: rusqlite::Error) -> PultError {
    PultError::store(format!("{action}: {err}"))
}
