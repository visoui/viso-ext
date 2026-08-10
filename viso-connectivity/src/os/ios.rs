//! iOS connectivity backend. Shares the `Network.framework` implementation
//! with macOS (see [`apple`]).

#[path = "apple.rs"]
mod apple;

pub(crate) use apple::{check, watch};
