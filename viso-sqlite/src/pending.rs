//! The answer to a call, which the database's thread gives later.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use viso_common::{Reply, ServiceError, ServiceResult};

use crate::{Error, Result};

/// The answer to a call the database's thread is working on. Any executor
/// awaits it; code without one polls it with [`Pending::try_take`].
#[must_use = "a call's answer does nothing unless awaited or polled"]
#[derive(Debug)]
pub struct Pending<T> {
    reply: Reply<Result<T>>,
}

impl<T> Pending<T> {
    pub(crate) fn new(reply: Reply<Result<T>>) -> Self {
        Pending { reply }
    }

    /// A call already answered.
    pub fn ready(result: Result<T>) -> Self {
        Pending::new(Reply::ready(Ok(result)))
    }

    /// The answer, if it has come and was not taken yet.
    pub fn try_take(&mut self) -> Option<Result<T>> {
        self.reply.try_take().map(flatten)
    }
}

impl<T> Future for Pending<T> {
    type Output = Result<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.get_mut().reply).poll(cx).map(flatten)
    }
}

/// A reply's answer: a completer dropped unanswered is a thread gone.
fn flatten<T>(answer: ServiceResult<Result<T>>) -> Result<T> {
    match answer {
        Ok(result) => result,
        Err(ServiceError::Unsupported) => Err(Error::Unsupported),
        Err(_) => Err(Error::Closed),
    }
}
