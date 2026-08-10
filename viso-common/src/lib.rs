//! Types the `viso-*` extension crates share: where a picked or shared file
//! lives, the one-shot answer an asynchronous OS request returns, and where
//! the user's leave for a guarded capability stands.

mod location;
mod permission;
mod reply;

pub use location::FileLocation;
pub use permission::PermissionState;
pub use reply::{Completer, OnceCompleter, Reply, ServiceError, ServiceResult, reply};
