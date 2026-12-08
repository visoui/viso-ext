//! A local SQLite database for Viso apps: a file under the app's data
//! folder, brought up to date by migrations, its calls run on a thread of
//! its own and answered later, so the UI never waits for the disk.
//!
//! ```no_run
//! use viso_sqlite::{Database, FromRow, Result, Row, params};
//!
//! struct Note {
//!     id: i64,
//!     title: String,
//! }
//!
//! impl FromRow for Note {
//!     fn from_row(row: &Row<'_>) -> Result<Self> {
//!         Ok(Note { id: row.get("id")?, title: row.get("title")? })
//!     }
//! }
//!
//! # async fn run() -> Result<()> {
//! let db = Database::open("notes.db", &[
//!     "CREATE TABLE note (id INTEGER PRIMARY KEY, title TEXT NOT NULL)",
//!     "ALTER TABLE note ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0",
//! ])
//! .await?;
//! let id = db.insert("INSERT INTO note (title) VALUES (?)", params!["Groceries"]).await?;
//! let notes: Vec<Note> = db.query("SELECT id, title FROM note ORDER BY id", params![]).await?;
//! let count: i64 = db.query_one("SELECT count(*) FROM note", params![]).await?.unwrap_or(0);
//! # let _ = (id, notes, count);
//! # Ok(())
//! # }
//! ```
//!
//! Each call answers a [`Pending`], which any executor awaits and code
//! without one polls with [`Pending::try_take`]. The calls on one file run
//! in the order they were made, on the one connection the process keeps
//! to it. [`Database::transaction`] runs a body of calls that commit
//! together; [`Database::in_memory`] is a database for tests.
//!
//! With the `dsl` feature, [`dsl`] is the `viso::sqlite` library `.vs`
//! views import.
//!
//! # Platforms
//!
//! SQLite is compiled into the app from its C sources, the same version
//! everywhere: macOS, iOS, Android, Windows and Linux. On the web every
//! call fails with [`Error::Unsupported`].

mod database;
#[cfg(feature = "dsl")]
pub mod dsl;
mod error;
mod pending;
mod value;

pub use database::{Database, FromRow, Index, Row, Transaction};
#[cfg(feature = "dsl")]
pub use dsl::NATIVES;
pub use error::{Code, Error, Result};
pub use pending::Pending;
/// rusqlite, for [`Database::call`].
#[cfg(not(target_arch = "wasm32"))]
pub use rusqlite;
pub use value::{Column, Value, ValueRef};
