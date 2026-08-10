//! A transport answering from the test's own routes, for testing what an
//! app does with its server's answers, offline.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::clock::Instant;

use crate::exchange::Exchange;
use crate::socket::refused;
use crate::{Channel, Error, Headers, Link, Message, Method, Request, Sent, Transport, timer};

/// What a [`Mock`] answers a request with.
pub struct Reply {
    status: u16,
    headers: Headers,
    chunks: Vec<Vec<u8>>,
    delay: Option<Duration>,
    error: Option<Error>,
    hang: bool,
}

impl Reply {
    /// A response of `status`, with no body.
    pub fn new(status: u16) -> Reply {
        Reply {
            status,
            headers: Headers::new(),
            chunks: Vec::new(),
            delay: None,
            error: None,
            hang: false,
        }
    }

    /// No response: the request fails with `error`.
    pub fn error(error: Error) -> Reply {
        Reply {
            error: Some(error),
            ..Reply::new(0)
        }
    }

    /// No response ever, for a timeout or a cancel to end.
    pub fn hang() -> Reply {
        Reply {
            hang: true,
            ..Reply::new(0)
        }
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Reply {
        self.headers.set(name, value);
        self
    }

    /// The body, of `content_type`, as one chunk.
    pub fn body(self, content_type: &str, bytes: impl Into<Vec<u8>>) -> Reply {
        self.header("Content-Type", content_type)
            .chunks([bytes.into()])
    }

    pub fn text(self, text: impl Into<String>) -> Reply {
        self.body("text/plain; charset=utf-8", text.into())
    }

    #[cfg(feature = "json")]
    pub fn json<T: serde::Serialize + ?Sized>(self, value: &T) -> Reply {
        self.body(
            "application/json",
            serde_json::to_vec(value).expect("encodes"),
        )
    }

    /// `value` in ASUN, binary where `binary`.
    #[cfg(feature = "asun")]
    pub fn asun<T: asun::AsunEncode + asun::AsunEncodeBinary + ?Sized>(
        self,
        value: &T,
        binary: bool,
    ) -> Reply {
        if binary {
            self.body(
                crate::ASUN_BINARY,
                asun::encode_binary(value).expect("encodes"),
            )
        } else {
            self.body(crate::ASUN, asun::encode(value).expect("encodes"))
        }
    }

    /// The body as these chunks, each told apart.
    pub fn chunks(mut self, chunks: impl IntoIterator<Item = Vec<u8>>) -> Reply {
        self.chunks = chunks.into_iter().collect();
        let length: usize = self.chunks.iter().map(Vec::len).sum();
        self.header("Content-Length", length.to_string())
    }

    /// Answers after `delay`.
    pub fn delay(mut self, delay: Duration) -> Reply {
        self.delay = Some(delay);
        self
    }

    fn deliver(self, exchange: &Exchange) {
        if let Some(error) = self.error {
            return exchange.fail(error);
        }
        exchange.respond(self.status, self.headers, String::new());
        for chunk in self.chunks {
            exchange.receive(chunk);
        }
        exchange.finish();
    }
}

type Route = (
    Option<Method>,
    String,
    Box<dyn Fn(&Request) -> Reply + Send + Sync>,
);

/// What a mock socket answers each message with.
type Answer = Arc<dyn Fn(&Message) -> Vec<Message> + Send + Sync>;

struct Routes {
    routes: Vec<Route>,
    sockets: Vec<(String, Answer)>,
    seen: Vec<Request>,
}

/// A transport answering each request from the first route matching its
/// method and path, else with 404; it keeps the requests it saw. Clones
/// share routes and requests, so a test keeps one to look at after.
///
/// ```ignore
/// let mock = Mock::new().on(Method::Get, "/users/7", |_| Reply::new(200).text("Ann"));
/// let client = Client::builder().base_url("https://api.test").transport(mock.clone()).build();
/// ```
#[derive(Clone)]
pub struct Mock {
    routes: Arc<Mutex<Routes>>,
}

impl Default for Mock {
    fn default() -> Mock {
        Mock::new()
    }
}

impl Mock {
    pub fn new() -> Mock {
        Mock {
            routes: Arc::new(Mutex::new(Routes {
                routes: Vec::new(),
                sockets: Vec::new(),
                seen: Vec::new(),
            })),
        }
    }

    /// Answers `method` (any, where `None`) on `path` with what `reply`
    /// makes of the request.
    pub fn route(
        self,
        method: Option<Method>,
        path: &str,
        reply: impl Fn(&Request) -> Reply + Send + Sync + 'static,
    ) -> Mock {
        self.routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .routes
            .push((method, path.to_owned(), Box::new(reply)));
        self
    }

    /// Answers `method` on `path`.
    pub fn on(
        self,
        method: Method,
        path: &str,
        reply: impl Fn(&Request) -> Reply + Send + Sync + 'static,
    ) -> Mock {
        self.route(Some(method), path, reply)
    }

    /// Opens a WebSocket on `path`, answering each message with what
    /// `answer` makes of it, choosing the first protocol offered, and
    /// closing as the app closes it.
    pub fn on_socket(
        self,
        path: &str,
        answer: impl Fn(&Message) -> Vec<Message> + Send + Sync + 'static,
    ) -> Mock {
        self.routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sockets
            .push((path.to_owned(), Arc::new(answer)));
        self
    }

    /// The requests it was sent, in order, a socket's opening too.
    pub fn requests(&self) -> Vec<Request> {
        self.routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .seen
            .clone()
    }
}

/// The path of `url`: after its authority, before its query.
fn path(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.find('/').map_or("/", |at| &rest[at..]);
    rest.split(['?', '#']).next().unwrap_or("/")
}

impl Transport for Mock {
    fn start(&self, request: &Request, exchange: Arc<Exchange>) {
        let reply = {
            let mut routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
            routes.seen.push(request.clone());
            let wanted = path(&request.url);
            routes
                .routes
                .iter()
                .find(|(method, path, _)| {
                    method.is_none_or(|m| m == request.method) && path == wanted
                })
                .map_or_else(|| Reply::new(404), |(_, _, reply)| reply(request))
        };
        if reply.hang {
            return;
        }
        match reply.delay {
            Some(delay) => {
                let key = timer::at(Instant::now() + delay, {
                    let exchange = exchange.clone();
                    move || reply.deliver(&exchange)
                });
                exchange.on_abort(move || timer::cancel(key));
            }
            None => reply.deliver(&exchange),
        }
    }

    fn connect(&self, request: &Request, protocols: &[String], channel: Arc<Channel>) {
        let answer = {
            let mut routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
            routes.seen.push(request.clone());
            let wanted = path(&request.url);
            routes
                .sockets
                .iter()
                .find(|(path, _)| path == wanted)
                .map(|(_, answer)| answer.clone())
        };
        let Some(answer) = answer else {
            return channel.fail(refused(404, Headers::new()));
        };
        channel.link(Arc::new(MockLink {
            channel: Arc::downgrade(&channel),
            answer,
        }));
        channel.opened(protocols.first().cloned());
    }
}

/// A mock socket's end.
struct MockLink {
    channel: std::sync::Weak<Channel>,
    answer: Answer,
}

impl Link for MockLink {
    fn send(&self, message: Message, sent: Sent) {
        sent(Ok(()));
        if let Some(channel) = self.channel.upgrade() {
            for answer in (self.answer)(&message) {
                channel.receive(answer);
            }
        }
    }

    fn close(&self, code: u16, reason: &str) {
        if let Some(channel) = self.channel.upgrade() {
            channel.closed(code, reason.to_owned());
        }
    }

    fn flow(&self, _go: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_matches_the_path_alone() {
        assert_eq!(path("https://a.test/v1/users?id=1#x"), "/v1/users");
        assert_eq!(path("https://a.test"), "/");
        assert_eq!(path("/x?y"), "/x");
    }
}
