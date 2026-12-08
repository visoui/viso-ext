//! `viso::sqlite` for `.vs` views (the `dsl` feature): open a database,
//! migrate it, write to it and read its rows into state, with no Rust of
//! the app's own.
//!
//! ```vs
//! import viso::sqlite::{Row, Value, open, query, insert, text, int}
//!
//! export component Notes {
//!     state notes: List<Row> = []
//!     state said = ""
//!
//!     task load() -> Result<List<Row>, String> {
//!         await open("notes.db", [
//!             "CREATE TABLE note (id INTEGER PRIMARY KEY, title TEXT NOT NULL)",
//!         ])?
//!         await query("notes.db", "SELECT id, title FROM note ORDER BY id DESC", [])
//!     }
//!
//!     task add(title: String) -> Result<List<Row>, String> {
//!         await insert("notes.db", "INSERT INTO note (title) VALUES (?)", [Value::text(title)])?
//!         await query("notes.db", "SELECT id, title FROM note ORDER BY id DESC", [])
//!     }
//!
//!     effect begin {
//!         start load() as loading {
//!             success (rows) { notes = rows }
//!             error (why) { said = why }
//!         }
//!     }
//!
//!     view {
//!         Column {
//!             for note in notes key "{int(note, 0)}" {
//!                 Text(text(note, 1))
//!             }
//!             Button("Add") {
//!                 on click {
//!                     start add("Note {notes.len() + 1}") as adding {
//!                         success (rows) { notes = rows }
//!                         error (why) { said = why }
//!                     }
//!                 }
//!             }
//!             Text(said)
//!         }
//!     }
//! }
//! ```
//!
//! A database is named by its path, as [`Database::open`] takes it:
//! `open` brings it to the last of its migrations, and the other calls
//! name it after. A statement's `?`s bind a list of `Value`s
//! (`Value::text(title)`, `Value::int(3)`, `Value::real(0.5)`,
//! `Value::null`); a row is its columns' `Value`s, in the order the query
//! names them, which `text`, `int`, `real` and `is_null` read by index
//! from 0. They read loosely, as SQLite casts: a null as `""` or 0, an
//! integer as its digits. A blob reads as a null.
//!
//! The library holds the databases it opened for the process;
//! [`use_database`] puts one in place of a name, an in-memory one for a
//! headless test.

use std::cell::RefCell;
use std::collections::HashMap;

use viso::native::{NativeData, NativeLibrary, native};

use crate::{Database, FromRow, Pending, Result as DbResult, ValueRef};

/// The library `.vs` imports as `viso::sqlite`.
pub static NATIVES: &[&NativeLibrary] = &[&SQLITE];

static SQLITE: NativeLibrary = NativeLibrary {
    path: "viso::sqlite",
    version: 1,
    functions: &[
        // Opens the database `name` and brings it to the last of
        // `migrations`.
        native!(task "open" async |_cx, name: String, migrations: Vec<String>| -> Result<(), String> {
            let migrations: Vec<&str> = migrations.iter().map(String::as_str).collect();
            let pending = match with(|l| l.get(&name).cloned()) {
                Some(open) => open.migrate(&migrations),
                None => Database::open(&name, &migrations),
            };
            Ok(async move {
                Ok(match pending.await {
                    Ok(database) => {
                        with(|l| l.databases.insert(name, database));
                        Ok(())
                    }
                    Err(error) => Err(error.to_string()),
                })
            })
        }),
        // Lets the database `name` go: the next call names it again only
        // after `open`.
        native!(action "close" |_cx, name: String| -> () {
            with(|l| l.databases.remove(&name));
            Ok(())
        }),
        // Runs `sql` with `params`, answering how many rows it changed.
        native!(task "execute" async |_cx, name: String, sql: String, params: Vec<Value>| -> Result<i64, String> {
            let pending = database(&name).map(|db| db.execute(sql, bound(params)));
            Ok(async move { Ok(answer(pending).await.map(|n| n as i64)) })
        }),
        // Runs the `INSERT` `sql` with `params`, answering the new row's id.
        native!(task "insert" async |_cx, name: String, sql: String, params: Vec<Value>| -> Result<i64, String> {
            let pending = database(&name).map(|db| db.insert(sql, bound(params)));
            Ok(async move { Ok(answer(pending).await) })
        }),
        // Runs `sql` once for each of `rows`, all in one transaction,
        // answering how many rows they changed.
        native!(task "execute_many" async |_cx, name: String, sql: String, rows: Vec<Vec<Value>>| -> Result<i64, String> {
            let pending = database(&name).map(|db| {
                db.transaction(move |tx| {
                    rows.into_iter().try_fold(0, |changed, row| {
                        Ok(changed + tx.execute(&sql, &bound(row))? as i64)
                    })
                })
            });
            Ok(async move { Ok(answer(pending).await) })
        }),
        // The rows `sql` with `params` finds.
        native!(task "query" async |_cx, name: String, sql: String, params: Vec<Value>| -> Result<Vec<Row>, String> {
            let pending = database(&name).map(|db| db.query(sql, bound(params)));
            Ok(async move { Ok(answer(pending).await) })
        }),
        // The first row `sql` with `params` finds, if any.
        native!(task "query_one" async |_cx, name: String, sql: String, params: Vec<Value>| -> Result<Option<Row>, String> {
            let pending = database(&name).map(|db| db.query_one(sql, bound(params)));
            Ok(async move { Ok(answer(pending).await) })
        }),
        // The column at `index` of `row`, as text.
        native!(fn "text" |_cx, row: Row, index: i64| -> String {
            Ok(match row.at(index) {
                Some(Value::Text(text)) => text.clone(),
                Some(Value::Int(i)) => i.to_string(),
                Some(Value::Real(r)) => r.to_string(),
                Some(Value::Null) | None => String::new(),
            })
        })
        .pure(),
        // The column at `index` of `row`, as an integer.
        native!(fn "int" |_cx, row: Row, index: i64| -> i64 {
            Ok(match row.at(index) {
                Some(Value::Int(i)) => *i,
                Some(Value::Real(r)) => *r as i64,
                Some(Value::Text(text)) => text.trim().parse().unwrap_or(0),
                Some(Value::Null) | None => 0,
            })
        })
        .pure(),
        // The column at `index` of `row`, as a real.
        native!(fn "real" |_cx, row: Row, index: i64| -> f64 {
            Ok(match row.at(index) {
                Some(Value::Real(r)) => *r,
                Some(Value::Int(i)) => *i as f64,
                Some(Value::Text(text)) => text.trim().parse().unwrap_or(0.0),
                Some(Value::Null) | None => 0.0,
            })
        })
        .pure(),
        // Whether the column at `index` of `row` is null, or not there.
        native!(fn "is_null" |_cx, row: Row, index: i64| -> bool {
            Ok(matches!(row.at(index), Some(Value::Null) | None))
        })
        .pure(),
    ],
    types: &[Value::TYPE, Row::TYPE],
    traits: &[],
    derives: &[],
    widgets: &[],
    session: None,
};

/// A value a statement binds or a column holds ([`crate::Value`]); a blob
/// reads as a null.
#[derive(Debug, Clone, PartialEq, NativeData)]
#[native(path = "viso::sqlite::Value")]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

/// A row a query found: its columns' values, in the order it names them.
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::sqlite::Row")]
pub struct Row {
    pub values: Vec<Value>,
}

impl Row {
    fn at(&self, index: i64) -> Option<&Value> {
        usize::try_from(index).ok().and_then(|i| self.values.get(i))
    }
}

impl FromRow for Row {
    fn from_row(row: &crate::Row<'_>) -> DbResult<Self> {
        let values = (0..row.len())
            .map(|i| {
                row.get::<crate::Value>(i)
                    .map(|value| match value.as_ref() {
                        ValueRef::Integer(i) => Value::Int(i),
                        ValueRef::Real(r) => Value::Real(r),
                        ValueRef::Text(t) => Value::Text(t.to_owned()),
                        ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                    })
            })
            .collect::<DbResult<_>>()?;
        Ok(Row { values })
    }
}

/// Has the library work on `database` when a view names `name`: an
/// in-memory one in a headless test. `open` then migrates it.
pub fn use_database(name: impl Into<String>, database: Database) {
    with(|l| l.databases.insert(name.into(), database));
}

thread_local! {
    /// The databases the views opened: views run on the UI thread.
    static LIBRARY: RefCell<Library> = RefCell::new(Library::default());
}

#[derive(Default)]
struct Library {
    databases: HashMap<String, Database>,
}

impl Library {
    fn get(&self, name: &str) -> Option<&Database> {
        self.databases.get(name)
    }
}

fn with<T>(f: impl FnOnce(&mut Library) -> T) -> T {
    LIBRARY.with(|library| f(&mut library.borrow_mut()))
}

/// The database `name`, opened before.
fn database(name: &str) -> Result<Database, String> {
    with(|l| l.get(name).cloned()).ok_or_else(|| format!("`{name}` is not open: `open` it first"))
}

/// `params` as the crate binds them.
fn bound(params: Vec<Value>) -> Vec<crate::Value> {
    params
        .into_iter()
        .map(|value| match value {
            Value::Null => crate::Value::Null,
            Value::Int(i) => crate::Value::Integer(i),
            Value::Real(r) => crate::Value::Real(r),
            Value::Text(t) => crate::Value::Text(t),
        })
        .collect()
}

async fn answer<T>(pending: Result<Pending<T>, String>) -> Result<T, String> {
    pending?.await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema() {
        viso::native::check(NATIVES, "natives.json");
    }
}
