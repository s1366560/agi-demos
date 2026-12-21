//! Bounded WAL read-only connection pool + dedicated writer connection +
//! `tokio::task::spawn_blocking` execution bridge for `agistack-storage-sqlite`.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use agistack_core::ports::{CoreError, CoreResult};
use rusqlite::{Connection, OpenFlags};
use tokio::sync::Semaphore;

use crate::schema;

/// Default bounded WAL reader pool size (kept lean for Linux VmRSS budget).
pub const DEFAULT_READER_POOL_SIZE: usize = 4;
pub const MIN_READER_POOL_SIZE: usize = 4;
pub const MAX_READER_POOL_SIZE: usize = 8;

struct ReaderPool {
    idle: Mutex<Vec<Connection>>,
    available: Condvar,
    capacity: usize,
}

impl ReaderPool {
    fn new(conns: Vec<Connection>) -> Self {
        let capacity = conns.len();
        Self {
            idle: Mutex::new(conns),
            available: Condvar::new(),
            capacity,
        }
    }

    fn checkout(&self) -> PooledReader<'_> {
        let mut guard = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(conn) = guard.pop() {
                return PooledReader {
                    pool: self,
                    conn: Some(conn),
                };
            }
            guard = self
                .available
                .wait(guard)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct PooledReader<'a> {
    pool: &'a ReaderPool,
    conn: Option<Connection>,
}

impl Deref for PooledReader<'_> {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.conn
            .as_ref()
            .expect("pooled sqlite reader connection missing")
    }
}

impl Drop for PooledReader<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            if !conn.is_autocommit() {
                let _ = conn.execute_batch("ROLLBACK");
            }
            let mut guard = self.pool.idle.lock().unwrap_or_else(|e| e.into_inner());
            guard.push(conn);
            self.pool.available.notify_one();
        }
    }
}

fn open_reader_connection(path: &Path) -> CoreResult<Connection> {
    // Each connection in `ReaderPool::idle` is checked out exclusively by one
    // `PooledReader` at a time and transferred across threads under `Mutex`.
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .map_err(|e| CoreError::Storage(format!("open sqlite reader: {e}")))?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA query_only = ON;
         PRAGMA foreign_keys = ON;
         PRAGMA trusted_schema = OFF;",
    )
    .map_err(|e| CoreError::Storage(format!("configure sqlite reader: {e}")))?;
    Ok(conn)
}

struct SqliteDbInner {
    writer: Arc<Mutex<Connection>>,
    readers: Option<ReaderPool>,
    read_gate: Arc<Semaphore>,
    write_gate: Arc<Semaphore>,
}

/// Shared SQLite database handle backed by a dedicated writer mutex and, for
/// file-backed databases, a bounded pool of read-only WAL connections.
#[derive(Clone)]
pub(crate) struct SqliteDb {
    inner: Arc<SqliteDbInner>,
}

impl SqliteDb {
    pub(crate) fn open_file(path: &Path, requested_readers: usize) -> CoreResult<Self> {
        // 1. OS-level read-only preflight before creating directories or opening RW.
        schema::preflight_file(path)?;

        // 2. Ensure parent directory exists.
        let base_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        std::fs::create_dir_all(&base_dir)
            .map_err(|e| CoreError::Storage(format!("create sqlite dir: {e}")))?;

        // 3. Open dedicated writer and validate + run incremental migrations.
        let writer_flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut writer = Connection::open_with_flags(path, writer_flags)
            .map_err(|e| CoreError::Storage(format!("open sqlite: {e}")))?;
        schema::init_schema(&mut writer)?;

        // 4. Open bounded WAL read-only connection pool strictly after WAL & migrations commit.
        let pool_size = requested_readers.clamp(MIN_READER_POOL_SIZE, MAX_READER_POOL_SIZE);
        let mut readers = Vec::with_capacity(pool_size);
        for _ in 0..pool_size {
            readers.push(open_reader_connection(path)?);
        }

        Ok(Self {
            inner: Arc::new(SqliteDbInner {
                writer: Arc::new(Mutex::new(writer)),
                readers: Some(ReaderPool::new(readers)),
                read_gate: Arc::new(Semaphore::new(pool_size)),
                write_gate: Arc::new(Semaphore::new(1)),
            }),
        })
    }

    pub(crate) fn open_in_memory() -> CoreResult<Self> {
        let mut writer = Connection::open_in_memory()
            .map_err(|e| CoreError::Storage(format!("open in-memory sqlite: {e}")))?;
        schema::init_schema(&mut writer)?;
        Ok(Self::from_writer(Arc::new(Mutex::new(writer))))
    }

    pub(crate) fn from_writer(writer: Arc<Mutex<Connection>>) -> Self {
        Self {
            inner: Arc::new(SqliteDbInner {
                writer,
                readers: None,
                read_gate: Arc::new(Semaphore::new(1)),
                write_gate: Arc::new(Semaphore::new(1)),
            }),
        }
    }

    pub(crate) fn reader_pool_size(&self) -> usize {
        self.inner.readers.as_ref().map_or(0, |pool| pool.capacity)
    }

    #[cfg(test)]
    pub(crate) fn writer(&self) -> &Arc<Mutex<Connection>> {
        &self.inner.writer
    }

    fn maybe_block_in_place<F, T>(f: F) -> T
    where
        F: FnOnce() -> T,
    {
        if tokio::runtime::Handle::try_current()
            .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        {
            tokio::task::block_in_place(f)
        } else {
            f()
        }
    }

    /// Execute a read-only closure on a pooled WAL reader (or writer for `:memory:`).
    pub(crate) fn read_sync<F, T>(&self, f: F) -> CoreResult<T>
    where
        F: FnOnce(&Connection) -> CoreResult<T>,
    {
        Self::maybe_block_in_place(|| {
            if let Some(pool) = &self.inner.readers {
                let conn = pool.checkout();
                f(&conn)
            } else {
                let conn = self
                    .inner
                    .writer
                    .lock()
                    .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
                f(&conn)
            }
        })
    }

    /// Execute a write closure on the dedicated writer connection.
    pub(crate) fn write_sync<F, T>(&self, f: F) -> CoreResult<T>
    where
        F: FnOnce(&mut Connection) -> CoreResult<T>,
    {
        Self::maybe_block_in_place(|| {
            let mut conn = self
                .inner
                .writer
                .lock()
                .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
            f(&mut conn)
        })
    }

    /// Execute a read-only closure off Tokio async worker threads via `spawn_blocking`,
    /// bounded by the reader pool semaphore (with inline fallback only when no Tokio
    /// runtime is active, e.g. `futures::executor::block_on` unit tests).
    pub(crate) async fn read_async<F, T>(&self, f: F) -> CoreResult<T>
    where
        F: FnOnce(&Connection) -> CoreResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return self.read_sync(f);
        };
        let permit = Arc::clone(&self.inner.read_gate)
            .acquire_owned()
            .await
            .map_err(|_| CoreError::Storage("sqlite reader gate closed".into()))?;
        let db = self.clone();
        handle
            .spawn_blocking(move || {
                let _permit = permit;
                db.read_sync(f)
            })
            .await
            .map_err(|e| CoreError::Storage(format!("sqlite read task join: {e}")))?
    }

    /// Execute a multi-statement read closure inside a `BEGIN DEFERRED` MVCC WAL
    /// read snapshot so every statement observes one consistent point-in-time view
    /// without blocking writers. Rolls back automatically on drop or unwind.
    pub(crate) fn read_snapshot_sync<F, T>(&self, f: F) -> CoreResult<T>
    where
        F: FnOnce(&Connection) -> CoreResult<T>,
    {
        self.read_sync(|conn| {
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| CoreError::Storage(format!("begin sqlite read snapshot: {e}")))?;
            let result = f(&tx);
            drop(tx);
            result
        })
    }

    /// Execute a multi-statement read closure off Tokio worker threads inside a
    /// `BEGIN DEFERRED` MVCC WAL read snapshot.
    pub(crate) async fn read_snapshot_async<F, T>(&self, f: F) -> CoreResult<T>
    where
        F: FnOnce(&Connection) -> CoreResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return self.read_snapshot_sync(f);
        };
        let permit = Arc::clone(&self.inner.read_gate)
            .acquire_owned()
            .await
            .map_err(|_| CoreError::Storage("sqlite reader gate closed".into()))?;
        let db = self.clone();
        handle
            .spawn_blocking(move || {
                let _permit = permit;
                db.read_snapshot_sync(f)
            })
            .await
            .map_err(|e| CoreError::Storage(format!("sqlite read snapshot task join: {e}")))?
    }

    /// Execute a write closure off Tokio async worker threads via `spawn_blocking`,
    /// serialized by the writer gate semaphore.
    pub(crate) async fn write_async<F, T>(&self, f: F) -> CoreResult<T>
    where
        F: FnOnce(&mut Connection) -> CoreResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return self.write_sync(f);
        };
        let permit = Arc::clone(&self.inner.write_gate)
            .acquire_owned()
            .await
            .map_err(|_| CoreError::Storage("sqlite writer gate closed".into()))?;
        let db = self.clone();
        handle
            .spawn_blocking(move || {
                let _permit = permit;
                db.write_sync(f)
            })
            .await
            .map_err(|e| CoreError::Storage(format!("sqlite write task join: {e}")))?
    }
}
