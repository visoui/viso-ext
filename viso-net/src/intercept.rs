//! What runs around each request: before it goes, on the response, on an
//! error — to add a token, log, answer from a cache or try again.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use crate::{Error, Request, Response, Result};

/// A boxed future an interceptor answers with.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What an interceptor makes of an error.
pub enum Recover {
    /// Passes it on: to the next interceptor, and at the last to the app.
    Fail(Error),
    /// Sends the request again as it went, the request interceptors not
    /// run again.
    Retry,
    /// Answers with this response instead.
    Respond(Response),
}

/// Runs around each request a client sends, in the order added: each may
/// change the request, check the response, and recover from an error. A
/// method left out passes on what it is given.
pub trait Interceptor: Send + Sync + 'static {
    /// Before the request is sent; an error fails it, through
    /// [`error`](Self::error).
    fn request<'a>(&'a self, request: &'a mut Request) -> BoxFuture<'a, Result<()>> {
        let _ = request;
        Box::pin(async { Ok(()) })
    }

    /// On a response whose status the client takes; an error fails it,
    /// through [`error`](Self::error).
    fn response<'a>(&'a self, response: Response) -> BoxFuture<'a, Result<Response>> {
        Box::pin(async move { Ok(response) })
    }

    /// On an error, with the request that met it and how many times it
    /// has been tried again.
    fn error<'a>(
        &'a self,
        error: Error,
        request: &'a Request,
        retries: u32,
    ) -> BoxFuture<'a, Recover> {
        let _ = (request, retries);
        Box::pin(async move { Recover::Fail(error) })
    }
}

/// An interceptor of plain closures, which [`ClientBuilder`] makes.
///
/// [`ClientBuilder`]: crate::ClientBuilder
pub(crate) enum Hook {
    Request(OnRequest),
    Response(OnResponse),
    Error(OnError),
}

type OnRequest = Box<dyn Fn(&mut Request) -> Result<()> + Send + Sync>;
type OnResponse = Box<dyn Fn(&Response) -> Result<()> + Send + Sync>;
type OnError = Box<dyn Fn(&Error, &Request) + Send + Sync>;

impl Interceptor for Hook {
    fn request<'a>(&'a self, request: &'a mut Request) -> BoxFuture<'a, Result<()>> {
        let result = match self {
            Hook::Request(hook) => hook(request),
            _ => Ok(()),
        };
        Box::pin(async move { result })
    }

    fn response<'a>(&'a self, response: Response) -> BoxFuture<'a, Result<Response>> {
        let result = match self {
            Hook::Response(hook) => hook(&response).map(|()| response),
            _ => Ok(response),
        };
        Box::pin(async move { result })
    }

    fn error<'a>(
        &'a self,
        error: Error,
        request: &'a Request,
        _retries: u32,
    ) -> BoxFuture<'a, Recover> {
        if let Hook::Error(hook) = self {
            hook(&error, request);
        }
        Box::pin(async move { Recover::Fail(error) })
    }
}

/// Tries again what failed for a passing reason — the network, a timeout,
/// a server busy — where sending twice is safe: up to `attempts` more
/// times, waiting twice as long each time, or as long as the server's
/// `Retry-After` says.
#[derive(Clone, Debug)]
pub struct Retry {
    attempts: u32,
    delay: Duration,
    max_delay: Duration,
}

impl Retry {
    /// Up to `attempts` more tries, the first after 200 ms, none after
    /// more than 10 s.
    pub fn new(attempts: u32) -> Retry {
        Retry {
            attempts,
            delay: Duration::from_millis(200),
            max_delay: Duration::from_secs(10),
        }
    }

    /// The wait before the first try again, doubled each time after.
    pub fn delay(mut self, delay: Duration) -> Retry {
        self.delay = delay;
        self
    }

    /// The longest wait.
    pub fn max_delay(mut self, max_delay: Duration) -> Retry {
        self.max_delay = max_delay;
        self
    }

    fn wait(&self, error: &Error, retries: u32) -> Duration {
        let asked = match error {
            Error::Status(response) => response
                .header("retry-after")
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(Duration::from_secs),
            _ => None,
        };
        asked
            .unwrap_or_else(|| self.delay.saturating_mul(1 << retries.min(16)))
            .min(self.max_delay)
    }
}

impl Interceptor for Retry {
    fn error<'a>(
        &'a self,
        error: Error,
        request: &'a Request,
        retries: u32,
    ) -> BoxFuture<'a, Recover> {
        Box::pin(async move {
            if retries >= self.attempts || !error.is_transient() || !request.method.is_idempotent()
            {
                return Recover::Fail(error);
            }
            crate::sleep(self.wait(&error, retries)).await;
            Recover::Retry
        })
    }
}
