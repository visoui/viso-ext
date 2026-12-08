//! What a statement binds and a row holds: SQLite's five storage classes,
//! and the Rust types read from them.

use crate::{Error, Result};

/// A value SQLite stores: what a statement's `?` binds, and what a column
/// holds.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Value {
    #[default]
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

/// A column's value, borrowed from its row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ValueRef<'a> {
    Null,
    Integer(i64),
    Real(f64),
    Text(&'a str),
    Blob(&'a [u8]),
}

impl ValueRef<'_> {
    /// The value, owned.
    pub fn to_owned(self) -> Value {
        match self {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(i) => Value::Integer(i),
            ValueRef::Real(r) => Value::Real(r),
            ValueRef::Text(t) => Value::Text(t.to_owned()),
            ValueRef::Blob(b) => Value::Blob(b.to_owned()),
        }
    }

    /// Its storage class, as a message names it.
    pub(crate) fn class(self) -> &'static str {
        match self {
            ValueRef::Null => "null",
            ValueRef::Integer(_) => "an integer",
            ValueRef::Real(_) => "a real",
            ValueRef::Text(_) => "text",
            ValueRef::Blob(_) => "a blob",
        }
    }
}

impl Value {
    /// The value, borrowed.
    pub fn as_ref(&self) -> ValueRef<'_> {
        match self {
            Value::Null => ValueRef::Null,
            Value::Integer(i) => ValueRef::Integer(*i),
            Value::Real(r) => ValueRef::Real(*r),
            Value::Text(t) => ValueRef::Text(t),
            Value::Blob(b) => ValueRef::Blob(b),
        }
    }
}

macro_rules! integers {
    ($($ty:ty),*) => {$(
        impl From<$ty> for Value {
            fn from(value: $ty) -> Self {
                Value::Integer(i64::from(value))
            }
        }
    )*};
}

integers!(i8, i16, i32, i64, u8, u16, u32, bool);

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Value::Real(value)
    }
}

impl From<f32> for Value {
    fn from(value: f32) -> Self {
        Value::Real(f64::from(value))
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Value::Text(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Value::Text(value.to_owned())
    }
}

impl From<&String> for Value {
    fn from(value: &String) -> Self {
        Value::Text(value.clone())
    }
}

impl From<Vec<u8>> for Value {
    fn from(value: Vec<u8>) -> Self {
        Value::Blob(value)
    }
}

impl From<&[u8]> for Value {
    fn from(value: &[u8]) -> Self {
        Value::Blob(value.to_owned())
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(value: Option<T>) -> Self {
        value.map_or(Value::Null, Into::into)
    }
}

/// The values a statement's `?`s bind, in order, as [`Value`]s:
/// `params![title, 3, None::<i64>]`; `params![]` for none.
#[macro_export]
macro_rules! params {
    () => {
        ::std::vec::Vec::<$crate::Value>::new()
    };
    ($($param:expr),+ $(,)?) => {
        ::std::vec![$($crate::Value::from($param)),+]
    };
}

/// A Rust type a column is read as. A null reads only as an `Option` or a
/// [`Value`]; an integer as any integer type it fits, a `bool` (zero or
/// not) or an `f64`; a real as an `f64`.
pub trait Column: Sized {
    /// `value` as this type.
    ///
    /// # Errors
    ///
    /// The value is of a class this type is not read from, or out of its
    /// range: say why, as [`Error::column`] does.
    fn column(value: ValueRef<'_>) -> Result<Self>;
}

impl Column for Value {
    fn column(value: ValueRef<'_>) -> Result<Self> {
        Ok(value.to_owned())
    }
}

impl Column for i64 {
    fn column(value: ValueRef<'_>) -> Result<Self> {
        match value {
            ValueRef::Integer(i) => Ok(i),
            other => Err(mismatch(other, "an i64")),
        }
    }
}

macro_rules! narrow_integers {
    ($($ty:ty),*) => {$(
        impl Column for $ty {
            fn column(value: ValueRef<'_>) -> Result<Self> {
                let wide = i64::column(value)?;
                <$ty>::try_from(wide).map_err(|_| {
                    Error::column(format!("{wide} does not fit in {}", stringify!($ty)))
                })
            }
        }
    )*};
}

narrow_integers!(i8, i16, i32, u8, u16, u32, u64, usize);

impl Column for bool {
    fn column(value: ValueRef<'_>) -> Result<Self> {
        Ok(i64::column(value)? != 0)
    }
}

impl Column for f64 {
    fn column(value: ValueRef<'_>) -> Result<Self> {
        match value {
            ValueRef::Real(r) => Ok(r),
            ValueRef::Integer(i) => Ok(i as f64),
            other => Err(mismatch(other, "an f64")),
        }
    }
}

impl Column for f32 {
    fn column(value: ValueRef<'_>) -> Result<Self> {
        f64::column(value).map(|r| r as f32)
    }
}

impl Column for String {
    fn column(value: ValueRef<'_>) -> Result<Self> {
        match value {
            ValueRef::Text(t) => Ok(t.to_owned()),
            other => Err(mismatch(other, "a String")),
        }
    }
}

impl Column for Vec<u8> {
    fn column(value: ValueRef<'_>) -> Result<Self> {
        match value {
            ValueRef::Blob(b) => Ok(b.to_owned()),
            ValueRef::Text(t) => Ok(t.as_bytes().to_owned()),
            other => Err(mismatch(other, "bytes")),
        }
    }
}

impl<T: Column> Column for Option<T> {
    fn column(value: ValueRef<'_>) -> Result<Self> {
        match value {
            ValueRef::Null => Ok(None),
            other => T::column(other).map(Some),
        }
    }
}

fn mismatch(value: ValueRef<'_>, ty: &str) -> Error {
    Error::column(format!("{} does not read as {ty}", value.class()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_bind_from_rust_and_read_back_as_it() {
        assert_eq!(
            crate::params!["a", 3, true, 1.5, None::<i64>, vec![1u8]],
            [
                Value::Text("a".into()),
                Value::Integer(3),
                Value::Integer(1),
                Value::Real(1.5),
                Value::Null,
                Value::Blob(vec![1]),
            ]
        );
        assert!(crate::params![].is_empty());
        assert_eq!(u8::column(ValueRef::Integer(7)).unwrap(), 7);
        assert!(u8::column(ValueRef::Integer(300)).is_err());
        assert_eq!(f64::column(ValueRef::Integer(2)).unwrap(), 2.0);
        assert_eq!(Option::<String>::column(ValueRef::Null).unwrap(), None);
        let error = String::column(ValueRef::Null).unwrap_err();
        assert_eq!(error.to_string(), "null does not read as a String");
    }
}
