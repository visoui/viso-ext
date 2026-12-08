//! Why a call to the database produced no result.

use std::fmt;
use std::path::PathBuf;

/// What a call to the database answers.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why a call to the database produced no result.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Error {
    /// SQLite refused or failed the statement: a broken constraint, a
    /// syntax error, a full disk.
    Sqlite { code: Code, message: String },
    /// A column held a value the type it was read as is not read from (a
    /// null as a `String`), or one out of its range.
    Column { column: String, message: String },
    /// Migration `version` (the first is 1) failed. The database stays at
    /// the version before it.
    Migration { version: u32, error: Box<Error> },
    /// The database is at `version`, past the `migrations` this app knows:
    /// a newer app migrated it.
    Newer { version: u32, migrations: u32 },
    /// The file at `path` could not be opened, or its folder made.
    Open { path: PathBuf, message: String },
    /// A transaction's body rejected it for a reason of its own; it was
    /// rolled back.
    Rejected(String),
    /// A body the call ran panicked, saying this. The database goes on.
    Panicked(String),
    /// The database's thread is gone.
    Closed,
    /// No SQLite here: the web.
    Unsupported,
}

/// What kind of failure SQLite reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Code {
    /// A `UNIQUE`, `NOT NULL`, `CHECK` or foreign key constraint.
    Constraint,
    /// Another connection holds the lock past the busy timeout.
    Busy,
    /// A lock within this connection.
    Locked,
    /// A write to a database opened, or kept, read-only.
    ReadOnly,
    /// The disk, or the database's size limit, is full.
    Full,
    /// The file is damaged.
    Corrupt,
    /// The file is not an SQLite database.
    NotADatabase,
    /// The file could not be opened.
    CannotOpen,
    /// A statement or binding misused: the wrong number of parameters, rows
    /// from a statement that returns none.
    Misuse,
    /// Anything else, a syntax error among them.
    Other,
}

impl Error {
    /// A column read as a type it does not hold, `message` saying why; the
    /// row names the column.
    pub fn column(message: impl Into<String>) -> Error {
        Error::Column {
            column: String::new(),
            message: message.into(),
        }
    }

    /// Whether SQLite reported `code`.
    pub fn is(&self, code: Code) -> bool {
        match self {
            Error::Sqlite { code: own, .. } => *own == code,
            Error::Migration { error, .. } => error.is(code),
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Sqlite { message, .. } => f.write_str(message),
            Error::Column { column, message } if column.is_empty() => f.write_str(message),
            Error::Column { column, message } => write!(f, "column `{column}`: {message}"),
            Error::Migration { version, error } => write!(f, "migration {version}: {error}"),
            Error::Newer {
                version,
                migrations,
            } => write!(
                f,
                "the database is at version {version}, past the {migrations} migrations this app knows"
            ),
            Error::Open { path, message } => write!(f, "`{}`: {message}", path.display()),
            Error::Rejected(why) => f.write_str(why),
            Error::Panicked(why) => write!(f, "the call panicked: {why}"),
            Error::Closed => f.write_str("the database is closed"),
            Error::Unsupported => f.write_str("no SQLite here"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Migration { error, .. } => Some(error.as_ref()),
            _ => None,
        }
    }
}
