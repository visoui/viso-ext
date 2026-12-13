//! A database file and the thread that works on it.
//!
//! Each file the process opens has one connection, owned by a thread of
//! its own, which runs the calls on it in the order they were made. A
//! second `open` of the same file shares it. The connection closes once
//! the last [`Database`] for it is dropped and its calls are done.

use std::path::Path;
use std::sync::Arc;

use crate::value::{Column, Value, ValueRef};
use crate::{Error, Pending, Result};

#[cfg(not(target_arch = "wasm32"))]
use self::native::{Connection, Inner};

/// An SQLite database: a file under the app's data folder, or one kept in
/// memory. Cloning it is cheap; every clone works on the one connection.
#[derive(Clone)]
pub struct Database {
    #[cfg(not(target_arch = "wasm32"))]
    inner: Arc<Inner>,
    #[cfg(target_arch = "wasm32")]
    inner: Arc<()>,
}

/// A type a row is read as: a tuple of [`Column`]s, one column's type, or
/// a type of the app's own that reads its fields from the row.
///
/// ```
/// use viso_sqlite::{FromRow, Result, Row};
///
/// struct Note {
///     id: i64,
///     title: String,
///     pinned: bool,
/// }
///
/// impl FromRow for Note {
///     fn from_row(row: &Row<'_>) -> Result<Self> {
///         Ok(Note {
///             id: row.get("id")?,
///             title: row.get("title")?,
///             pinned: row.get("pinned")?,
///         })
///     }
/// }
/// ```
pub trait FromRow: Sized {
    /// `row` as this type.
    ///
    /// # Errors
    ///
    /// A column is missing, or holds what its type is not read from.
    fn from_row(row: &Row<'_>) -> Result<Self>;
}

impl<T: Column> FromRow for T {
    fn from_row(row: &Row<'_>) -> Result<Self> {
        row.get(0)
    }
}

macro_rules! tuples {
    ($(($($ty:ident $i:tt),+))*) => {$(
        impl<$($ty: Column),+> FromRow for ($($ty,)+) {
            fn from_row(row: &Row<'_>) -> Result<Self> {
                Ok(($(row.get::<$ty>($i)?,)+))
            }
        }
    )*};
}

tuples! {
    (A 0)
    (A 0, B 1)
    (A 0, B 1, C 2)
    (A 0, B 1, C 2, D 3)
    (A 0, B 1, C 2, D 3, E 4)
    (A 0, B 1, C 2, D 3, E 4, F 5)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7)
}

/// A row a query found, read while the query runs.
pub struct Row<'r> {
    #[cfg(not(target_arch = "wasm32"))]
    row: &'r rusqlite::Row<'r>,
    #[cfg(target_arch = "wasm32")]
    row: (Never, std::marker::PhantomData<&'r ()>),
}

/// Where a column is in its row: its index from 0, or its name.
pub trait Index: sealed::Sealed {}

impl Index for usize {}
impl Index for &str {}

mod sealed {
    /// What reads the column a [`super::Index`] names.
    pub trait Sealed {
        /// The column, as a message names it.
        fn describe(&self) -> String;

        #[cfg(not(target_arch = "wasm32"))]
        fn read<'a>(
            &self,
            row: &'a rusqlite::Row<'_>,
        ) -> rusqlite::Result<rusqlite::types::ValueRef<'a>>;
    }

    impl Sealed for usize {
        fn describe(&self) -> String {
            self.to_string()
        }

        #[cfg(not(target_arch = "wasm32"))]
        fn read<'a>(
            &self,
            row: &'a rusqlite::Row<'_>,
        ) -> rusqlite::Result<rusqlite::types::ValueRef<'a>> {
            row.get_ref(*self)
        }
    }

    impl Sealed for &str {
        fn describe(&self) -> String {
            (*self).to_owned()
        }

        #[cfg(not(target_arch = "wasm32"))]
        fn read<'a>(
            &self,
            row: &'a rusqlite::Row<'_>,
        ) -> rusqlite::Result<rusqlite::types::ValueRef<'a>> {
            row.get_ref(*self)
        }
    }
}

/// A transaction, inside [`Database::transaction`]'s body: its calls run
/// at once on the database's thread, and the body's `Ok` commits them all.
pub struct Transaction<'t> {
    connection: &'t Connection,
}

/// What cannot be: a row where there is no SQLite.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
enum Never {}

/// The connection there is not where there is no SQLite.
#[cfg(target_arch = "wasm32")]
struct Connection;

impl Database {
    /// Opens the database at `path`, under the app's data folder when
    /// relative (its `databases` folder: `notes.db` there), and brings it
    /// to the last of `migrations`.
    ///
    /// The database's `user_version` counts the migrations it has had.
    /// Each one it lacks runs in a transaction of its own, which sets the
    /// version after it: a migration never runs twice, and one that fails
    /// leaves the database as it was before it. Append to `migrations`;
    /// never change one that has shipped. A statement SQLite does not run
    /// in a transaction (`VACUUM`, `PRAGMA journal_mode`) has no place in
    /// one.
    ///
    /// The file opens in WAL mode, with foreign keys on and a five-second
    /// busy timeout. Opening a file already open shares its connection,
    /// and runs the migrations it lacks.
    pub fn open(path: impl AsRef<Path>, migrations: &[&str]) -> Pending<Database> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let database = match native::resolve(path.as_ref()) {
                Ok(path) => Database {
                    inner: native::shared(path),
                },
                Err(error) => return Pending::ready(Err(error)),
            };
            database.migrate(migrations)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (path, migrations);
            Pending::ready(Err(Error::Unsupported))
        }
    }

    /// A database of its own kept in memory, gone with the last clone:
    /// for a test, or a cache.
    pub fn in_memory(migrations: &[&str]) -> Pending<Database> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Database {
                inner: native::spawn(None),
            }
            .migrate(migrations)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = migrations;
            Pending::ready(Err(Error::Unsupported))
        }
    }

    /// The file it is kept in; `None` for one in memory.
    pub fn path(&self) -> Option<&Path> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.inner.path.as_deref()
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }

    /// Runs `sql` with `params` bound to its `?`s, answering how many rows
    /// it changed.
    pub fn execute(&self, sql: impl Into<String>, params: Vec<Value>) -> Pending<usize> {
        let sql = sql.into();
        self.submit(move |connection| transaction_of(connection).execute(&sql, &params))
    }

    /// Runs the `INSERT` `sql` with `params`, answering the rowid of the row
    /// it added.
    pub fn insert(&self, sql: impl Into<String>, params: Vec<Value>) -> Pending<i64> {
        let sql = sql.into();
        self.submit(move |connection| transaction_of(connection).insert(&sql, &params))
    }

    /// Runs the statements in `sql`, `;` between them, binding none.
    pub fn execute_batch(&self, sql: impl Into<String>) -> Pending<()> {
        let sql = sql.into();
        self.submit(move |connection| transaction_of(connection).execute_batch(&sql))
    }

    /// The rows `sql` with `params` finds, each read as a `T`.
    pub fn query<T: FromRow + Send + 'static>(
        &self,
        sql: impl Into<String>,
        params: Vec<Value>,
    ) -> Pending<Vec<T>> {
        let sql = sql.into();
        self.submit(move |connection| transaction_of(connection).query(&sql, &params))
    }

    /// The first row `sql` with `params` finds, read as a `T`; `None` when
    /// it finds none.
    pub fn query_one<T: FromRow + Send + 'static>(
        &self,
        sql: impl Into<String>,
        params: Vec<Value>,
    ) -> Pending<Option<T>> {
        let sql = sql.into();
        self.submit(move |connection| transaction_of(connection).query_one(&sql, &params))
    }

    /// Runs `body` in a transaction on the database's thread: its `Ok`
    /// commits what it did, its `Err` (or a panic) rolls it back. The
    /// transaction takes the write lock as it begins, so it never fails
    /// half way for another connection's write.
    ///
    /// ```no_run
    /// # async fn run(db: viso_sqlite::Database) -> viso_sqlite::Result<()> {
    /// use viso_sqlite::{Error, params};
    ///
    /// db.transaction(|tx| {
    ///     let stock: i64 = tx
    ///         .query_one("SELECT stock FROM item WHERE id = ?", &params![7])?
    ///         .unwrap_or(0);
    ///     if stock == 0 {
    ///         return Err(Error::Rejected("sold out".into()));
    ///     }
    ///     tx.execute("UPDATE item SET stock = stock - 1 WHERE id = ?", &params![7])?;
    ///     tx.insert("INSERT INTO sale (item) VALUES (?)", &params![7])
    /// })
    /// .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn transaction<R: Send + 'static>(
        &self,
        body: impl FnOnce(&Transaction<'_>) -> Result<R> + Send + 'static,
    ) -> Pending<R> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.submit(move |connection| native::transaction(connection, body))
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = body;
            Pending::ready(Err(Error::Unsupported))
        }
    }

    /// Runs `f` on the database's thread with rusqlite's connection, for
    /// what this crate does not say: a function of the app's own, a
    /// backup, a blob read in pieces.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut rusqlite::Connection) -> rusqlite::Result<R> + Send + 'static,
    ) -> Pending<R> {
        self.submit(move |connection| f(connection).map_err(native::sqlite))
    }

    /// Brings it to the last of `migrations`, answering it.
    #[cfg_attr(all(target_arch = "wasm32", not(feature = "dsl")), allow(dead_code))]
    pub(crate) fn migrate(&self, migrations: &[&str]) -> Pending<Database> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let migrations: Vec<String> = migrations.iter().map(|&m| m.to_owned()).collect();
            let database = self.clone();
            self.submit(move |connection| {
                native::migrate(connection, &migrations)?;
                Ok(database)
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = migrations;
            Pending::ready(Err(Error::Unsupported))
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn submit<R: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<R> + Send + 'static,
    ) -> Pending<R> {
        self.inner.submit(work)
    }

    #[cfg(target_arch = "wasm32")]
    fn submit<R: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<R> + Send + 'static,
    ) -> Pending<R> {
        let _ = (work, &self.inner);
        Pending::ready(Err(Error::Unsupported))
    }
}

impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database")
            .field("path", &self.path())
            .finish_non_exhaustive()
    }
}

/// The connection's statements, as a transaction's are, outside of one.
fn transaction_of(connection: &mut Connection) -> Transaction<'_> {
    Transaction { connection }
}

impl Transaction<'_> {
    /// Runs `sql` with `params`, answering how many rows it changed.
    ///
    /// # Errors
    ///
    /// SQLite refused the statement.
    pub fn execute(&self, sql: &str, params: &[Value]) -> Result<usize> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            native::execute(self.connection, sql, params)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (self.connection, sql, params);
            Err(Error::Unsupported)
        }
    }

    /// Runs the `INSERT` `sql` with `params`, answering the rowid of the
    /// row it added.
    ///
    /// # Errors
    ///
    /// SQLite refused the statement.
    pub fn insert(&self, sql: &str, params: &[Value]) -> Result<i64> {
        self.execute(sql, params)?;
        #[cfg(not(target_arch = "wasm32"))]
        {
            Ok(self.connection.last_insert_rowid())
        }
        #[cfg(target_arch = "wasm32")]
        {
            Err(Error::Unsupported)
        }
    }

    /// Runs the statements in `sql`, binding none.
    ///
    /// # Errors
    ///
    /// SQLite refused one of them; those before it ran.
    pub fn execute_batch(&self, sql: &str) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.connection.execute_batch(sql).map_err(native::sqlite)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (self.connection, sql);
            Err(Error::Unsupported)
        }
    }

    /// The rows `sql` with `params` finds, each read as a `T`.
    ///
    /// # Errors
    ///
    /// SQLite refused the statement, or a row does not read as a `T`.
    pub fn query<T: FromRow>(&self, sql: &str, params: &[Value]) -> Result<Vec<T>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            native::rows(self.connection, sql, params, usize::MAX)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (self.connection, sql, params);
            Err(Error::Unsupported)
        }
    }

    /// The first row `sql` with `params` finds, as a `T`.
    ///
    /// # Errors
    ///
    /// SQLite refused the statement, or the row does not read as a `T`.
    pub fn query_one<T: FromRow>(&self, sql: &str, params: &[Value]) -> Result<Option<T>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Ok(native::rows(self.connection, sql, params, 1)?.pop())
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (self.connection, sql, params);
            Err(Error::Unsupported)
        }
    }
}

impl Row<'_> {
    /// The column at `index` (from 0, or its name), read as a `T`.
    ///
    /// # Errors
    ///
    /// There is no such column, or it holds what a `T` is not read from.
    pub fn get<T: Column>(&self, index: impl Index) -> Result<T> {
        let named = |error: Error| match error {
            Error::Column { column, message } if column.is_empty() => Error::Column {
                column: sealed::Sealed::describe(&index),
                message,
            },
            other => other,
        };
        T::column(self.value(&index).map_err(named)?).map_err(named)
    }

    /// How many columns it has.
    pub fn len(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.row.as_ref().column_count()
        }
        #[cfg(target_arch = "wasm32")]
        {
            match self.row.0 {}
        }
    }

    /// Whether it has no columns.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The name of the column at `index`.
    pub fn name(&self, index: usize) -> Option<&str> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.row.as_ref().column_name(index).ok()
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = index;
            match self.row.0 {}
        }
    }

    fn value(&self, index: &impl Index) -> Result<ValueRef<'_>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use rusqlite::types::ValueRef as Raw;
            let raw = sealed::Sealed::read(index, self.row).map_err(native::sqlite)?;
            Ok(match raw {
                Raw::Null => ValueRef::Null,
                Raw::Integer(i) => ValueRef::Integer(i),
                Raw::Real(r) => ValueRef::Real(r),
                Raw::Text(t) => ValueRef::Text(
                    std::str::from_utf8(t).map_err(|_| Error::column("text that is not UTF-8"))?,
                ),
                Raw::Blob(b) => ValueRef::Blob(b),
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = index;
            match self.row.0 {}
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::HashMap;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
    use std::time::Duration;

    use rusqlite::types::{ToSqlOutput, ValueRef as Raw};
    use rusqlite::{ErrorCode, TransactionBehavior, params_from_iter};
    use viso_common::reply;

    use super::{FromRow, Row, Transaction};
    use crate::{Code, Error, Pending, Result, Value};

    pub(super) use rusqlite::Connection;

    /// A call, run on the database's thread with its connection, or with
    /// why it did not open.
    type Job = Box<dyn FnOnce(std::result::Result<&mut Connection, &Error>) + Send>;

    /// What every clone of a [`super::Database`] shares: the way to its
    /// thread.
    pub(crate) struct Inner {
        jobs: mpsc::Sender<Job>,
        pub(super) path: Option<PathBuf>,
    }

    impl Inner {
        pub(super) fn submit<R: Send + 'static>(
            &self,
            work: impl FnOnce(&mut Connection) -> Result<R> + Send + 'static,
        ) -> Pending<R> {
            let (completer, reply) = reply();
            let job: Job = Box::new(move |connection| {
                let result = match connection {
                    Ok(connection) => catch_unwind(AssertUnwindSafe(|| work(connection)))
                        .unwrap_or_else(|panic| Err(Error::Panicked(said(&*panic)))),
                    Err(error) => Err(error.clone()),
                };
                completer.complete(Ok(result));
            });
            // A thread gone drops the job, whose completer then answers
            // that it is closed.
            let _ = self.jobs.send(job);
            Pending::new(reply)
        }
    }

    /// What a panic said.
    fn said(panic: &(dyn std::any::Any + Send)) -> String {
        panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "no message".to_owned())
    }

    /// The files open in the process, by path.
    fn open_files() -> &'static Mutex<HashMap<PathBuf, Weak<Inner>>> {
        static OPEN: OnceLock<Mutex<HashMap<PathBuf, Weak<Inner>>>> = OnceLock::new();
        OPEN.get_or_init(Default::default)
    }

    /// The database at `path`: the one open already, else a new one.
    pub(super) fn shared(path: PathBuf) -> Arc<Inner> {
        let mut open = open_files().lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|_, inner| inner.strong_count() > 0);
        if let Some(inner) = open.get(&path).and_then(Weak::upgrade) {
            return inner;
        }
        let inner = spawn(Some(path.clone()));
        open.insert(path, Arc::downgrade(&inner));
        inner
    }

    /// A database at `path` (in memory for `None`) with a thread of its
    /// own, which opens it and runs its calls until the last clone goes.
    pub(super) fn spawn(path: Option<PathBuf>) -> Arc<Inner> {
        let (jobs, calls) = mpsc::channel::<Job>();
        let at = path.clone();
        // A thread that did not start drops `calls`: each call answers
        // that the database is closed.
        let _ = std::thread::Builder::new()
            .name("viso-sqlite".into())
            .spawn(move || {
                let mut connection = connect(at.as_deref());
                for job in calls {
                    match &mut connection {
                        Ok(connection) => job(Ok(connection)),
                        Err(error) => job(Err(error)),
                    }
                }
            });
        Arc::new(Inner { jobs, path })
    }

    /// `path` under the app's data folder, when relative.
    pub(super) fn resolve(path: &Path) -> Result<PathBuf> {
        if path.is_absolute() {
            return Ok(path.to_owned());
        }
        data_dir()
            .map(|dir| dir.join(path))
            .ok_or_else(|| Error::Open {
                path: path.to_owned(),
                message: "the app has no data folder here".into(),
            })
    }

    /// Where the app keeps its databases: its own folder of the user's
    /// local data on a desktop, the sandbox's elsewhere.
    fn data_dir() -> Option<PathBuf> {
        let base = viso_dir::BaseDirs::new()?.data_local_dir().to_owned();
        let desktop = cfg!(any(target_os = "macos", windows, target_os = "linux"));
        let program = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()));
        Some(match program {
            Some(program) if desktop => base.join(program).join("databases"),
            _ => base.join("databases"),
        })
    }

    fn connect(path: Option<&Path>) -> Result<Connection> {
        let connection = match path {
            Some(path) => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| Error::Open {
                        path: path.to_owned(),
                        message: e.to_string(),
                    })?;
                }
                Connection::open(path).map_err(|e| Error::Open {
                    path: path.to_owned(),
                    message: e.to_string(),
                })?
            }
            None => Connection::open_in_memory().map_err(sqlite)?,
        };
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(sqlite)?;
        if path.is_some() {
            // Readers do not wait for a writer, and a commit syncs only
            // the log: what a crash of the app can lose, nothing.
            connection
                .query_row("PRAGMA journal_mode = WAL", [], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(sqlite)?;
            connection
                .pragma_update(None, "synchronous", "NORMAL")
                .map_err(sqlite)?;
        }
        connection
            .pragma_update(None, "foreign_keys", true)
            .map_err(sqlite)?;
        connection.set_prepared_statement_cache_capacity(64);
        Ok(connection)
    }

    /// Runs the `migrations` the database has not had, each in its own
    /// transaction with the version after it.
    pub(super) fn migrate(connection: &mut Connection, migrations: &[String]) -> Result<()> {
        let version: u32 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(sqlite)?;
        let known = u32::try_from(migrations.len()).unwrap_or(u32::MAX);
        if version > known {
            return Err(Error::Newer {
                version,
                migrations: known,
            });
        }
        for (done, sql) in (version..).zip(&migrations[version as usize..]) {
            let after = done + 1;
            let failed = |error: Error| Error::Migration {
                version: after,
                error: Box::new(error),
            };
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite)
                .map_err(failed)?;
            tx.execute_batch(sql).map_err(sqlite).map_err(failed)?;
            tx.pragma_update(None, "user_version", after)
                .map_err(sqlite)
                .map_err(failed)?;
            tx.commit().map_err(sqlite).map_err(failed)?;
        }
        Ok(())
    }

    pub(super) fn transaction<R>(
        connection: &mut Connection,
        body: impl FnOnce(&Transaction<'_>) -> Result<R>,
    ) -> Result<R> {
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sqlite)?;
        // Dropped on an error or a panic, the transaction rolls back.
        let done = body(&Transaction { connection: &tx })?;
        tx.commit().map_err(sqlite)?;
        Ok(done)
    }

    pub(super) fn execute(connection: &Connection, sql: &str, params: &[Value]) -> Result<usize> {
        connection
            .prepare_cached(sql)
            .and_then(|mut statement| statement.execute(params_from_iter(params)))
            .map_err(sqlite)
    }

    /// At most `limit` of the rows `sql` finds.
    pub(super) fn rows<T: FromRow>(
        connection: &Connection,
        sql: &str,
        params: &[Value],
        limit: usize,
    ) -> Result<Vec<T>> {
        let mut statement = connection.prepare_cached(sql).map_err(sqlite)?;
        let mut rows = statement.query(params_from_iter(params)).map_err(sqlite)?;
        let mut found = Vec::new();
        while found.len() < limit {
            match rows.next().map_err(sqlite)? {
                Some(row) => found.push(T::from_row(&Row { row })?),
                None => break,
            }
        }
        Ok(found)
    }

    impl rusqlite::ToSql for Value {
        fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
            Ok(ToSqlOutput::Borrowed(match self {
                Value::Null => Raw::Null,
                Value::Integer(i) => Raw::Integer(*i),
                Value::Real(r) => Raw::Real(*r),
                Value::Text(t) => Raw::Text(t.as_bytes()),
                Value::Blob(b) => Raw::Blob(b),
            }))
        }
    }

    /// rusqlite's error as the crate's.
    pub(crate) fn sqlite(error: rusqlite::Error) -> Error {
        let code = |code: ErrorCode| match code {
            ErrorCode::ConstraintViolation => Code::Constraint,
            ErrorCode::DatabaseBusy => Code::Busy,
            ErrorCode::DatabaseLocked => Code::Locked,
            ErrorCode::ReadOnly => Code::ReadOnly,
            ErrorCode::DiskFull | ErrorCode::TooBig => Code::Full,
            ErrorCode::DatabaseCorrupt => Code::Corrupt,
            ErrorCode::NotADatabase => Code::NotADatabase,
            ErrorCode::CannotOpen => Code::CannotOpen,
            ErrorCode::ApiMisuse => Code::Misuse,
            _ => Code::Other,
        };
        match error {
            rusqlite::Error::SqliteFailure(failure, message) => Error::Sqlite {
                code: code(failure.code),
                message: message.unwrap_or_else(|| failure.to_string()),
            },
            rusqlite::Error::SqlInputError {
                error, msg, offset, ..
            } => Error::Sqlite {
                code: code(error.code),
                message: format!("{msg}, at byte {offset}"),
            },
            rusqlite::Error::InvalidColumnName(name) => Error::Column {
                column: name,
                message: "no such column".into(),
            },
            rusqlite::Error::InvalidColumnIndex(index) => Error::Column {
                column: index.to_string(),
                message: "no such column".into(),
            },
            other => Error::Sqlite {
                code: Code::Misuse,
                message: other.to_string(),
            },
        }
    }
}
