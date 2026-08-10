//! A request as interceptors and transports see it, and the builder an app
//! makes one with.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::address;
use crate::client::{Client, Options, Validate};
use crate::exchange::Progress;
use crate::{Body, CancelToken, Error, Form, Headers, Pending};

/// What a request asks of the resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
    Options,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Head => "HEAD",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
            Method::Options => "OPTIONS",
        }
    }

    /// Whether sending it twice does what sending it once does, so it may
    /// be tried again.
    pub fn is_idempotent(self) -> bool {
        !matches!(self, Method::Post | Method::Patch)
    }
}

/// A request as it goes out: interceptors may change any of it before a
/// transport sends it.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: Method,
    /// The whole URL, its query included.
    pub url: String,
    pub headers: Headers,
    pub body: Body,
    /// How long it may take, from sending to the body's end.
    pub timeout: Option<Duration>,
    /// How long the server may go quiet: before answering, or between two
    /// chunks of the body.
    pub read_timeout: Option<Duration>,
    /// How many redirects it follows; at none, a redirect is the answer.
    pub redirects: u32,
}

/// A request being put together; [`send`](Self::send) sends it.
#[must_use = "a request does nothing until sent"]
pub struct RequestBuilder {
    client: Client,
    request: Request,
    path: String,
    query: Vec<(String, String)>,
    options: Options,
    /// The first error putting it together, told as it is sent.
    error: Option<Error>,
}

impl RequestBuilder {
    pub(crate) fn new(client: Client, method: Method, path: &str) -> RequestBuilder {
        let config = client.config();
        RequestBuilder {
            request: Request {
                method,
                url: String::new(),
                headers: config.headers.clone(),
                body: Body::Empty,
                timeout: config.timeout,
                read_timeout: config.read_timeout,
                redirects: config.redirects,
            },
            path: path.to_owned(),
            query: config.query.clone(),
            options: Options::default(),
            error: None,
            client,
        }
    }

    /// Adds `key=value` to the query.
    pub fn query(mut self, key: impl Into<String>, value: impl ToString) -> Self {
        self.query.push((key.into(), value.to_string()));
        self
    }

    /// Adds each pair to the query.
    pub fn queries<K: Into<String>, V: ToString>(
        mut self,
        pairs: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        self.query
            .extend(pairs.into_iter().map(|(k, v)| (k.into(), v.to_string())));
        self
    }

    /// Sets the header `name`, over the client's.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.request.headers.set(name, value);
        self
    }

    /// Sets each of `headers`, over the client's.
    pub fn headers(mut self, headers: &Headers) -> Self {
        self.request.headers.overlay(headers);
        self
    }

    /// Authorizes it with a bearer token.
    pub fn bearer(self, token: impl std::fmt::Display) -> Self {
        self.header("Authorization", format!("Bearer {token}"))
    }

    /// Sends `bytes`, of `content_type`.
    pub fn body(mut self, content_type: &str, bytes: impl Into<Vec<u8>>) -> Self {
        let bytes: Vec<u8> = bytes.into();
        self.request.body = Body::Bytes(bytes.into());
        if !self.request.headers.contains("content-type") {
            self.request.headers.set("Content-Type", content_type);
        }
        self
    }

    /// Sends the file at `path`, of `content_type`, read only as it goes.
    pub fn file(mut self, content_type: &str, path: impl AsRef<Path>) -> Self {
        let path = path.as_ref();
        match Body::file(path) {
            Ok(body) => {
                self.request.body = body;
                if !self.request.headers.contains("content-type") {
                    self.request.headers.set("Content-Type", content_type);
                }
            }
            Err(error) => {
                self.error
                    .get_or_insert(Error::Body(format!("{}: {error}", path.display())));
            }
        }
        self
    }

    /// Sends `form` as `multipart/form-data`, its files read only as they go.
    pub fn multipart(mut self, form: Form) -> Self {
        match form.finish() {
            Ok((content_type, body)) => {
                self.request.body = body;
                self.request.headers.set("Content-Type", content_type);
            }
            Err(error) => {
                self.error.get_or_insert(error);
            }
        }
        self
    }

    /// Sends `text` as UTF-8 plain text.
    pub fn text(self, text: impl Into<String>) -> Self {
        self.body("text/plain; charset=utf-8", text.into())
    }

    /// Sends `pairs` as a URL-encoded form.
    pub fn form<K: Into<String>, V: ToString>(
        self,
        pairs: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        let pairs: Vec<(String, String)> = pairs
            .into_iter()
            .map(|(k, v)| (k.into(), v.to_string()))
            .collect();
        self.body("application/x-www-form-urlencoded", address::form(&pairs))
    }

    /// Sends `value` as JSON.
    #[cfg(feature = "json")]
    pub fn json<T: serde::Serialize + ?Sized>(mut self, value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(bytes) => self.body("application/json", bytes),
            Err(error) => {
                self.error.get_or_insert(Error::Body(error.to_string()));
                self
            }
        }
    }

    /// Sends `value` as ASUN: text, or binary where the client prefers it.
    #[cfg(feature = "asun")]
    pub fn asun<T: asun::AsunEncode + asun::AsunEncodeBinary + ?Sized>(
        mut self,
        value: &T,
    ) -> Self {
        let encoded = if self.client.config().asun_binary {
            asun::encode_binary(value).map(|bytes| (crate::ASUN_BINARY, bytes))
        } else {
            asun::encode(value).map(|text| (crate::ASUN, text.into_bytes()))
        };
        match encoded {
            Ok((content_type, bytes)) => self.body(content_type, bytes),
            Err(error) => {
                self.error.get_or_insert(Error::Body(error.to_string()));
                self
            }
        }
    }

    /// How long it may take, from sending to the body's end, over the
    /// client's; each try has its own.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.request.timeout = Some(timeout);
        self
    }

    /// How long the server may go quiet, over the client's.
    pub fn read_timeout(mut self, timeout: Duration) -> Self {
        self.request.read_timeout = Some(timeout);
        self
    }

    /// How many redirects it follows, over the client's; at none, a
    /// redirect is the answer.
    pub fn redirects(mut self, redirects: u32) -> Self {
        self.request.redirects = redirects;
        self
    }

    /// Cancelled with `token`: its future, and the response's body after.
    pub fn cancel_with(mut self, token: &CancelToken) -> Self {
        self.options.cancel = Some(token.clone());
        self
    }

    /// Calls `progress` with the bytes of the body sent so far, and of how
    /// many, on the transport's thread.
    pub fn on_send(mut self, progress: impl Fn(u64, Option<u64>) + Send + Sync + 'static) -> Self {
        self.options.on_send = Some(Arc::new(progress) as Progress);
        self
    }

    /// Calls `progress` with the bytes of the response's body received so
    /// far, and of how many where it says, on the transport's thread.
    pub fn on_receive(
        mut self,
        progress: impl Fn(u64, Option<u64>) + Send + Sync + 'static,
    ) -> Self {
        self.options.on_receive = Some(Arc::new(progress) as Progress);
        self
    }

    /// Which statuses it takes, over the client's: others fail with
    /// [`Error::Status`].
    pub fn validate_status(mut self, valid: impl Fn(u16) -> bool + Send + Sync + 'static) -> Self {
        self.options.validate = Some(Arc::new(valid) as Validate);
        self
    }

    /// Sends it, through the client's interceptors; the future answers
    /// once the response's head has come, its body to read after.
    pub fn send(self) -> Pending {
        let RequestBuilder {
            client,
            mut request,
            path,
            query,
            options,
            error,
        } = self;
        let url = address::join(client.config().base_url.as_deref(), &path)
            .map(|url| address::with_query(&url, &query));
        let error = match url {
            Ok(url) => {
                request.url = url;
                error
            }
            Err(url_error) => error.or(Some(url_error)),
        };
        crate::client::send(client, request, options, error)
    }
}
