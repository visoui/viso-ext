//! The client: what every request it sends starts from, and the way one
//! goes — the interceptors, the transport, the status check, the tries.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use crate::exchange::{Exchange, Progress};
use crate::intercept::Hook;
use crate::{
    CancelToken, Error, Headers, Interceptor, Method, Recover, Request, RequestBuilder, Response,
    Result, SocketBuilder, Transport,
};

/// Which statuses a request takes.
pub(crate) type Validate = Arc<dyn Fn(u16) -> bool + Send + Sync>;

/// What a request is sent with besides itself.
#[derive(Clone, Default)]
pub(crate) struct Options {
    pub cancel: Option<CancelToken>,
    pub on_send: Option<Progress>,
    pub on_receive: Option<Progress>,
    pub validate: Option<Validate>,
}

pub(crate) struct Config {
    pub base_url: Option<String>,
    pub headers: Headers,
    pub query: Vec<(String, String)>,
    pub timeout: Option<Duration>,
    pub read_timeout: Option<Duration>,
    pub redirects: u32,
    #[cfg_attr(not(feature = "asun"), allow(dead_code))]
    pub asun_binary: bool,
    interceptors: Vec<Arc<dyn Interceptor>>,
    validate: Validate,
    transport: Arc<dyn Transport>,
}

impl Config {
    /// `request` through the request interceptors, in order.
    pub(crate) async fn intercept(&self, request: &mut Request) -> Result<()> {
        for interceptor in &self.interceptors {
            interceptor.request(request).await?;
        }
        Ok(())
    }

    pub(crate) fn transport(&self) -> &Arc<dyn Transport> {
        &self.transport
    }
}

/// Sends requests: cheap to clone, every clone the same client. Made with
/// [`Client::builder`], or [`Client::new`] for one with none of its own
/// settings.
///
/// ```ignore
/// let api = viso_net::Client::builder()
///     .base_url("https://api.example.com/v1")
///     .timeout(Duration::from_secs(15))
///     .interceptor(viso_net::Retry::new(2))
///     .build();
/// let user: User = api.get("/users/7").send().await?.asun().await?;
/// ```
#[derive(Clone)]
pub struct Client {
    config: Arc<Config>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("base_url", &self.config.base_url)
            .finish()
    }
}

impl Default for Client {
    fn default() -> Client {
        Client::new()
    }
}

impl Client {
    /// A client on the platform's network stack, with no base URL, which
    /// follows up to 10 redirects and takes 2xx statuses.
    pub fn new() -> Client {
        Client::builder().build()
    }

    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    pub(crate) fn config(&self) -> &Config {
        &self.config
    }

    /// A request of `method` for `path`: joined to the base URL, unless it
    /// names its own scheme.
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        RequestBuilder::new(self.clone(), method, path)
    }

    pub fn get(&self, path: &str) -> RequestBuilder {
        self.request(Method::Get, path)
    }

    pub fn head(&self, path: &str) -> RequestBuilder {
        self.request(Method::Head, path)
    }

    pub fn post(&self, path: &str) -> RequestBuilder {
        self.request(Method::Post, path)
    }

    pub fn put(&self, path: &str) -> RequestBuilder {
        self.request(Method::Put, path)
    }

    pub fn patch(&self, path: &str) -> RequestBuilder {
        self.request(Method::Patch, path)
    }

    pub fn delete(&self, path: &str) -> RequestBuilder {
        self.request(Method::Delete, path)
    }

    /// A WebSocket at `path`, on the base URL as a request's is: `http`
    /// and `https` URLs open as `ws` and `wss`.
    pub fn websocket(&self, path: &str) -> SocketBuilder {
        SocketBuilder::new(self.clone(), path)
    }

    /// A WebTransport session at `path`, on the base URL as a request's
    /// is, which must be `https`.
    #[cfg(feature = "webtransport")]
    pub fn webtransport(&self, path: &str) -> crate::WebTransportBuilder {
        crate::WebTransportBuilder::new(self.clone(), path)
    }
}

/// What a [`Client`] is made with.
#[must_use = "a builder does nothing until built"]
pub struct ClientBuilder {
    base_url: Option<String>,
    headers: Headers,
    query: Vec<(String, String)>,
    timeout: Option<Duration>,
    read_timeout: Option<Duration>,
    redirects: u32,
    asun_binary: bool,
    interceptors: Vec<Arc<dyn Interceptor>>,
    validate: Validate,
    transport: Option<Arc<dyn Transport>>,
}

impl Default for ClientBuilder {
    fn default() -> ClientBuilder {
        ClientBuilder {
            base_url: None,
            headers: Headers::new(),
            query: Vec::new(),
            timeout: None,
            read_timeout: None,
            redirects: 10,
            asun_binary: false,
            interceptors: Vec::new(),
            validate: Arc::new(|status| (200..300).contains(&status)),
            transport: None,
        }
    }
}

impl ClientBuilder {
    /// What paths are joined to.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    /// A header every request carries, unless it sets its own.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.set(name, value);
        self
    }

    /// A query pair every request carries.
    pub fn query(mut self, key: impl Into<String>, value: impl ToString) -> Self {
        self.query.push((key.into(), value.to_string()));
        self
    }

    /// How long a request may take, from sending to its body's end.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// How long the server may go quiet: before answering, or between two
    /// chunks of a body.
    pub fn read_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = Some(timeout);
        self
    }

    /// How many redirects a request follows; at none, a redirect is the
    /// answer.
    pub fn redirects(mut self, redirects: u32) -> Self {
        self.redirects = redirects;
        self
    }

    /// Which statuses requests take: others fail with [`Error::Status`].
    pub fn validate_status(mut self, valid: impl Fn(u16) -> bool + Send + Sync + 'static) -> Self {
        self.validate = Arc::new(valid);
        self
    }

    /// Asks for ASUN, binary first where `binary`, and sends it so.
    #[cfg(feature = "asun")]
    pub fn asun(mut self, binary: bool) -> Self {
        self.asun_binary = binary;
        let accept = if binary {
            format!("{}, {};q=0.9", crate::ASUN_BINARY, crate::ASUN)
        } else {
            format!("{}, {};q=0.9", crate::ASUN, crate::ASUN_BINARY)
        };
        self.header("Accept", accept)
    }

    /// Runs `interceptor` around each request, after those added before.
    pub fn interceptor(mut self, interceptor: impl Interceptor) -> Self {
        self.interceptors.push(Arc::new(interceptor));
        self
    }

    /// Calls `hook` on each request before it goes; an error fails it.
    pub fn on_request(
        self,
        hook: impl Fn(&mut Request) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.interceptor(Hook::Request(Box::new(hook)))
    }

    /// Calls `hook` on each response taken; an error fails it.
    pub fn on_response(
        self,
        hook: impl Fn(&Response) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.interceptor(Hook::Response(Box::new(hook)))
    }

    /// Calls `hook` on each error, with the request that met it.
    pub fn on_error(self, hook: impl Fn(&Error, &Request) + Send + Sync + 'static) -> Self {
        self.interceptor(Hook::Error(Box::new(hook)))
    }

    /// Sends through `transport` instead of the platform's stack: a mock's
    /// in tests, or one of the app's own.
    pub fn transport(mut self, transport: impl Transport) -> Self {
        self.transport = Some(Arc::new(transport));
        self
    }

    pub fn build(self) -> Client {
        Client {
            config: Arc::new(Config {
                base_url: self.base_url,
                headers: self.headers,
                query: self.query,
                timeout: self.timeout,
                read_timeout: self.read_timeout,
                redirects: self.redirects,
                asun_binary: self.asun_binary,
                interceptors: self.interceptors,
                validate: self.validate,
                transport: self.transport.unwrap_or_else(crate::platform::transport),
            }),
        }
    }
}

/// A request on its way: answers with the response once its head has come.
/// Dropping it cancels the request. It needs no async runtime; any executor
/// — the UI's tasks too — polls it.
#[must_use = "a request is cancelled when its future is dropped"]
pub struct Pending {
    future: Pin<Box<dyn Future<Output = Result<Response>> + Send>>,
    cancel: Option<CancelToken>,
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pending").finish_non_exhaustive()
    }
}

impl Future for Pending {
    type Output = Result<Response>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<Response>> {
        if let Some(token) = &self.cancel
            && token.wake_on_cancel(cx.waker())
        {
            return Poll::Ready(Err(Error::Cancelled));
        }
        self.future.as_mut().poll(cx)
    }
}

pub(crate) fn send(
    client: Client,
    request: Request,
    options: Options,
    error: Option<Error>,
) -> Pending {
    let cancel = options.cancel.clone();
    Pending {
        future: Box::pin(run(client, request, options, error)),
        cancel,
    }
}

/// The way a request goes: through the request interceptors, then the
/// transport and the response interceptors, then the error interceptors
/// on a failure, which may send it again.
async fn run(
    client: Client,
    mut request: Request,
    options: Options,
    mut error: Option<Error>,
) -> Result<Response> {
    let config = &client.config;
    if error.is_none()
        && let Err(failed) = config.intercept(&mut request).await
    {
        error = Some(failed);
    }
    let mut retries = 0;
    loop {
        let mut failed = match error.take() {
            Some(error) => error,
            None => match attempt(config, &request, &options).await {
                Ok(response) => match respond(config, response).await {
                    Ok(response) => return Ok(response),
                    Err(failed) => failed,
                },
                Err(failed) => failed,
            },
        };
        let mut again = false;
        for interceptor in &config.interceptors {
            match interceptor.error(failed, &request, retries).await {
                Recover::Fail(next) => failed = next,
                Recover::Retry => {
                    again = true;
                    failed = Error::Cancelled;
                    break;
                }
                Recover::Respond(response) => return Ok(response),
            }
        }
        if !again {
            return Err(failed);
        }
        retries += 1;
    }
}

/// A response taken, through the response interceptors.
async fn respond(config: &Config, mut response: Response) -> Result<Response> {
    for interceptor in &config.interceptors {
        response = interceptor.response(response).await?;
    }
    Ok(response)
}

/// One try: the transport sends it, and the head is checked.
async fn attempt(config: &Config, request: &Request, options: &Options) -> Result<Response> {
    let exchange = Exchange::new(options.on_send.clone(), options.on_receive.clone());
    if let Some(token) = &options.cancel {
        token.hold(&exchange);
    }
    exchange.watch(request.timeout, request.read_timeout);
    let taking = Taking(Some(exchange.clone()));
    config.transport.start(request, exchange.clone());
    let head = poll_fn(|cx| exchange.poll_head(cx)).await?;
    let response = Response::new(head, taking.hand_over());
    let valid = options.validate.as_ref().unwrap_or(&config.validate);
    if !valid(response.status()) {
        return Err(Error::Status(Box::new(response)));
    }
    Ok(response)
}

/// An exchange not yet handed to its response, given up if the future
/// waiting for its head is dropped.
struct Taking(Option<Arc<Exchange>>);

impl Taking {
    fn hand_over(mut self) -> Arc<Exchange> {
        self.0.take().expect("handed over once")
    }
}

impl Drop for Taking {
    fn drop(&mut self) {
        if let Some(exchange) = self.0.take() {
            exchange.abort(Error::Cancelled);
        }
    }
}
