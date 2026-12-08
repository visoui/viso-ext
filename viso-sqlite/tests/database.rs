//! A database on its thread: migrations by `user_version`, typed rows,
//! transactions that commit or roll back whole, and the errors SQLite
//! reports.

use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::Thread;

use viso_sqlite::{Code, Database, Error, FromRow, Result, Row, Value, params};

/// Waits for `future` on this thread.
fn wait<F: Future>(future: F) -> F::Output {
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(done) => return done,
            Poll::Pending => std::thread::park(),
        }
    }
}

const NOTES: &str = "CREATE TABLE note (id INTEGER PRIMARY KEY, title TEXT NOT NULL UNIQUE)";
const PINNED: &str = "ALTER TABLE note ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0";

#[derive(Debug, PartialEq)]
struct Note {
    id: i64,
    title: String,
    pinned: bool,
}

impl FromRow for Note {
    fn from_row(row: &Row<'_>) -> Result<Self> {
        Ok(Note {
            id: row.get("id")?,
            title: row.get("title")?,
            pinned: row.get("pinned")?,
        })
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("viso-sqlite-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir.join("data").join("notes.db")
}

fn version(db: &Database) -> i64 {
    wait(db.query_one("PRAGMA user_version", params![]))
        .unwrap()
        .unwrap()
}

#[test]
fn rows_read_as_records_tuples_and_single_values() {
    let db = wait(Database::in_memory(&[NOTES, PINNED])).unwrap();
    assert_eq!(version(&db), 2);
    assert_eq!(db.path(), None);
    let first =
        wait(db.insert("INSERT INTO note (title) VALUES (?)", params!["Groceries"])).unwrap();
    wait(db.insert(
        "INSERT INTO note (title, pinned) VALUES (?, ?)",
        params!["Taxes", true],
    ))
    .unwrap();
    let notes: Vec<Note> =
        wait(db.query("SELECT id, title, pinned FROM note ORDER BY id", params![])).unwrap();
    assert_eq!(
        notes,
        [
            Note {
                id: first,
                title: "Groceries".into(),
                pinned: false
            },
            Note {
                id: first + 1,
                title: "Taxes".into(),
                pinned: true
            },
        ]
    );
    let pairs: Vec<(String, Option<i64>)> =
        wait(db.query("SELECT title, NULL FROM note WHERE pinned = ?", params![1])).unwrap();
    assert_eq!(pairs, [("Taxes".to_owned(), None)]);
    let count: Option<i64> = wait(db.query_one("SELECT count(*) FROM note", params![])).unwrap();
    assert_eq!(count, Some(2));
    let none: Option<String> =
        wait(db.query_one("SELECT title FROM note WHERE id = ?", params![99])).unwrap();
    assert_eq!(none, None);
    let changed = wait(db.execute("UPDATE note SET pinned = 1", params![])).unwrap();
    assert_eq!(changed, 2);
    let values: Vec<(Value, Value)> = wait(db.query("SELECT x'0102', 1.5", params![])).unwrap();
    assert_eq!(values, [(Value::Blob(vec![1, 2]), Value::Real(1.5))]);
}

#[test]
fn a_file_runs_only_the_migrations_it_lacks_and_refuses_a_newer_version() {
    let path = scratch("migrate");
    {
        let db = wait(Database::open(&path, &[NOTES])).unwrap();
        assert_eq!(db.path(), Some(path.as_path()));
        wait(db.insert("INSERT INTO note (title) VALUES (?)", params!["kept"])).unwrap();
    }
    // `NOTES` again would fail: the table is there.
    let db = wait(Database::open(&path, &[NOTES, PINNED])).unwrap();
    assert_eq!(version(&db), 2);
    let notes: Vec<Note> = wait(db.query("SELECT id, title, pinned FROM note", params![])).unwrap();
    assert_eq!(notes[0].title, "kept");
    drop(db);

    let newer = wait(Database::open(&path, &[NOTES])).unwrap_err();
    assert_eq!(
        newer,
        Error::Newer {
            version: 2,
            migrations: 1
        }
    );

    // A migration that fails leaves the version before it.
    let broken = wait(Database::open(&path, &[NOTES, PINNED, "CREATE TABL oops"])).unwrap_err();
    assert!(
        matches!(broken, Error::Migration { version: 3, .. }),
        "{broken:?}"
    );
    assert!(broken.to_string().starts_with("migration 3: "), "{broken}");
    let db = wait(Database::open(&path, &[NOTES, PINNED])).unwrap();
    assert_eq!(version(&db), 2);
    let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
}

#[test]
fn one_file_opened_twice_shares_its_connection() {
    let path = scratch("shared");
    let a = wait(Database::open(&path, &[NOTES])).unwrap();
    let b = wait(Database::open(&path, &[NOTES])).unwrap();
    // A temporary table lives in its connection alone.
    wait(a.execute_batch("CREATE TEMP TABLE seen (x)")).unwrap();
    wait(b.execute("INSERT INTO seen VALUES (1)", params![])).unwrap();
    let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
}

#[test]
fn a_transaction_commits_whole_or_not_at_all() {
    let db = wait(Database::in_memory(&[NOTES, PINNED])).unwrap();
    let ids = wait(db.transaction(|tx| {
        let a = tx.insert("INSERT INTO note (title) VALUES (?)", &params!["a"])?;
        let b = tx.insert("INSERT INTO note (title) VALUES (?)", &params!["b"])?;
        Ok((a, b))
    }))
    .unwrap();
    assert_eq!(ids.1, ids.0 + 1);

    let rejected = wait(db.transaction(|tx| {
        tx.execute("DELETE FROM note", &[])?;
        Err::<(), _>(Error::Rejected("not today".into()))
    }))
    .unwrap_err();
    assert_eq!(rejected, Error::Rejected("not today".into()));

    let duplicate = wait(db.transaction(|tx| {
        tx.insert("INSERT INTO note (title) VALUES (?)", &params!["c"])?;
        tx.insert("INSERT INTO note (title) VALUES (?)", &params!["a"])
    }))
    .unwrap_err();
    assert!(duplicate.is(Code::Constraint), "{duplicate:?}");

    let panicked = wait(db.transaction(|tx| -> Result<()> {
        tx.execute("DELETE FROM note", &[])?;
        panic!("lost the thread")
    }))
    .unwrap_err();
    assert_eq!(panicked, Error::Panicked("lost the thread".into()));

    // None of the three changed anything, and the database goes on.
    let titles: Vec<String> =
        wait(db.query("SELECT title FROM note ORDER BY id", params![])).unwrap();
    assert_eq!(titles, ["a", "b"]);
}

#[test]
fn errors_name_what_went_wrong() {
    let db = wait(Database::in_memory(&[NOTES])).unwrap();
    let syntax = wait(db.execute("SELEC 1", params![])).unwrap_err();
    assert!(
        syntax.is(Code::Other) && syntax.to_string().contains("syntax"),
        "{syntax}"
    );
    let missing =
        wait(db.query::<Note>("SELECT id, title FROM note", params![])).unwrap_or_default();
    assert!(missing.is_empty());
    wait(db.insert("INSERT INTO note (title) VALUES ('x')", params![])).unwrap();
    let column = wait(db.query::<Note>("SELECT id, title FROM note", params![])).unwrap_err();
    assert_eq!(column.to_string(), "column `pinned`: no such column");
    let null = wait(db.query::<String>("SELECT NULL", params![])).unwrap_err();
    assert_eq!(
        null.to_string(),
        "column `0`: null does not read as a String"
    );
    let count = wait(db.execute("INSERT INTO note (title) VALUES (?)", params![])).unwrap_err();
    assert!(count.is(Code::Misuse) || count.is(Code::Other), "{count:?}");
    let call = wait(db.call(|c| c.query_row("SELECT 40 + 2", [], |r| r.get::<_, i64>(0)))).unwrap();
    assert_eq!(call, 42);
}
