# viso-sqlite

[![crates.io](https://img.shields.io/crates/v/viso-sqlite.svg)](https://crates.io/crates/viso-sqlite)
[![docs.rs](https://docs.rs/viso-sqlite/badge.svg)](https://docs.rs/viso-sqlite)
[![license](https://img.shields.io/crates/l/viso-sqlite.svg)](#license)

A local SQLite database for Viso apps. The file lives under the app's
data folder and is brought up to date by migrations. Rows are read as
the app's own types. Each call runs on the database's own thread and
answers later, so the UI never waits for the disk. SQLite comes from
[rusqlite](https://crates.io/crates/rusqlite), compiled into the app.

```rust
use viso_sqlite::{Database, FromRow, Result, Row, params};

struct Note {
    id: i64,
    title: String,
    done: bool,
}

impl FromRow for Note {
    fn from_row(row: &Row<'_>) -> Result<Self> {
        Ok(Note { id: row.get("id")?, title: row.get("title")?, done: row.get("done")? })
    }
}

let db = Database::open("notes.db", &[
    "CREATE TABLE note (id INTEGER PRIMARY KEY, title TEXT NOT NULL)",
    "ALTER TABLE note ADD COLUMN done INTEGER NOT NULL DEFAULT 0",
])
.await?;
let id = db.insert("INSERT INTO note (title) VALUES (?)", params!["Groceries"]).await?;
db.execute("UPDATE note SET done = 1 WHERE id = ?", params![id]).await?;
let notes: Vec<Note> = db.query("SELECT id, title, done FROM note ORDER BY id", params![]).await?;
let open: Option<i64> = db.query_one("SELECT count(*) FROM note WHERE done = 0", params![]).await?;
```

Every call answers a `Pending`. Any executor can await it, and code
without one can poll it with `try_take`.

## The database

`Database::open(path, migrations)` takes a relative `path` as a file in
the app's data folder, under `databases/`. An absolute path is used as
it is.

The process keeps one connection to each file, owned by a thread of its
own:
- The calls on a file run in the order they were made.
- A second `open` of the same file shares the connection.
- The connection closes once the last `Database` for it is dropped and
  its calls are done.

The file opens in WAL mode, so readers never wait for a writer, with
`synchronous = NORMAL`: a crash of the app loses no committed write.
Foreign keys are on, and a write waits up to five seconds for a lock.
Prepared statements are cached, so a query run again is not parsed
again.

`Database::in_memory(migrations)` is a database of its own, kept in
memory. Tests use it in place of a file.

## Migrations

The database's `user_version` counts the migrations it has had. `open`
runs each one it lacks in a transaction of its own, which also sets the
version:
- A migration never runs twice.
- One that fails leaves the database as it was before it, and `open`
  answers `Error::Migration { version, .. }`.
- A database a newer app migrated past the app's list answers
  `Error::Newer`.

Append to the list, and never change a migration that has shipped. A
migration may hold several statements separated by `;`. Leave out
statements SQLite does not run in a transaction, such as `VACUUM` or
`PRAGMA journal_mode`.

## Rows

A query reads each row as any type that implements `FromRow`:
- a type of the app's own, which reads its fields with `row.get(index)`,
  where `index` is the column's position from 0 or its name;
- a tuple of up to eight columns, such as `(String, Option<i64>)`;
- a single column's type, such as `i64` for `count(*)`.

How columns read as Rust types:
- A null reads only as an `Option` or a `Value`.
- An integer reads as any integer type it fits, a `bool` (zero or not)
  or an `f64`.
- Text reads as a `String`, and a blob as a `Vec<u8>`.
- A mismatch answers `Error::Column`, naming the column.

`params!` binds Rust values to a statement's `?`s: integers, `bool`,
floats, `&str` and `String`, bytes, and `Option`s of them (`None` binds
a null).

## Transactions

```rust
use viso_sqlite::{Error, params};

db.transaction(|tx| {
    let stock: i64 = tx.query_one("SELECT stock FROM item WHERE id = ?", &params![7])?.unwrap_or(0);
    if stock == 0 {
        return Err(Error::Rejected("sold out".into()));
    }
    tx.execute("UPDATE item SET stock = stock - 1 WHERE id = ?", &params![7])?;
    tx.insert("INSERT INTO sale (item) VALUES (?)", &params![7])
})
.await?;
```

The body runs on the database's thread, and its calls answer at once:
- An `Ok` commits the transaction.
- An `Err`, or a panic, rolls it back. A panic answers `Error::Panicked`,
  and the database goes on. This needs panics to unwind, not abort.
- The transaction takes the write lock as it begins, so another
  connection's write never makes it fail halfway.

`Database::call` runs a closure with rusqlite's own `Connection`, for
what this crate does not cover, such as a backup, a function of the
app's own or a blob read in pieces. The crate re-exports `rusqlite` for
it.

## Errors

| Error | When |
|---|---|
| `Sqlite { code, message }` | SQLite refused the statement. `code` is `Constraint`, `Busy`, `Locked`, `ReadOnly`, `Full`, `Corrupt`, `NotADatabase`, `CannotOpen`, `Misuse` or `Other`, a syntax error among the others. `error.is(Code::Constraint)` checks it. |
| `Column { column, message }` | A column is missing, or does not read as its type |
| `Migration { version, error }`, `Newer { .. }` | See [Migrations](#migrations) |
| `Open { path, message }` | The file could not be opened, or its folder made |
| `Rejected(why)` | A transaction body rejected it |
| `Panicked(why)` | A body panicked |
| `Unsupported` | The web |

## In `.vs`

With the `dsl` feature, views import `viso::sqlite` and need no Rust of
the app's own:

```toml
[dependencies]
viso-sqlite = { version = "0.3", features = ["dsl"] }
```

```vs
import viso::sqlite::{Row, Value, open, query, insert, text, int}

export component Notes {
    state notes: List<Row> = []
    state said = ""

    task load() -> Result<List<Row>, String> {
        await open("notes.db", [
            "CREATE TABLE note (id INTEGER PRIMARY KEY, title TEXT NOT NULL)",
        ])?
        await query("notes.db", "SELECT id, title FROM note ORDER BY id DESC", [])
    }

    task add(title: String) -> Result<List<Row>, String> {
        await insert("notes.db", "INSERT INTO note (title) VALUES (?)", [Value::text(title)])?
        await query("notes.db", "SELECT id, title FROM note ORDER BY id DESC", [])
    }

    effect begin {
        start load() as loading {
            success (rows) { notes = rows }
            error (why) { said = why }
        }
    }

    view {
        Column {
            for note in notes key "{int(note, 0)}" {
                Text(text(note, 1))
            }
            Button("Add") {
                on click {
                    start add("Note {notes.len() + 1}") as adding {
                        success (rows) { notes = rows }
                        error (why) { said = why }
                    }
                }
            }
            Text(said)
        }
    }
}
```

- A database is named by its path. `open(name, migrations)` opens and
  migrates it, and the other calls name it after that. `close(name)` lets
  it go.
- The calls are tasks:
  - `execute`, which answers the rows changed;
  - `insert`, which answers the new row's id;
  - `execute_many`, which runs one statement for each list of values,
    all in one transaction;
  - `query`, which answers a `List<Row>`;
  - `query_one`, which answers an `Option<Row>`.
- Parameters are a list of `Value`s: `Value::text(title)`,
  `Value::int(3)`, `Value::real(0.5)` and `Value::null`.
- A `Row` holds its columns' values, in the order the query names them.
  `text`, `int`, `real` and `is_null` read a column by its index from 0.
  They read loosely, as SQLite casts: a null reads as `""` or 0, and an
  integer reads as text as its digits. A blob reads as a null.
- `dsl::use_database(name, db)` puts a database in place of a name, such
  as an in-memory one for a headless test.

The `example` directory is a notes app in `.vs` alone. Its notes are
still there at the next launch.

## Platforms

| Platform | Database |
|---|---|
| macOS, Windows, Linux | the user's local data folder, in a folder named after the program |
| iOS | the sandbox's `Library/Application Support` |
| Android | the app's files directory |
| the web | none: every call fails with `Error::Unsupported` |

SQLite is compiled from its C sources into the app, so every platform
has the same version and features, not whatever the system ships. On
Android, Viso's packager hands the NDK's compiler to the build. A plain
`cargo build` for Android needs `CC_<target>` and `AR_<target>` set to
the NDK's `clang` and `llvm-ar`.

## Installation

```toml
[dependencies]
viso-sqlite = "0.3"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
