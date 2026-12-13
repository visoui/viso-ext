//! A response: its head at once, its body read as it comes or whole.

use std::future::poll_fn;
use std::sync::Arc;

use crate::exchange::{Exchange, Head};
use crate::{Error, Headers, Result};

/// A server's answer. Its body is read once, a chunk at a time or whole;
/// dropping it unread stops the transfer.
pub struct Response {
    status: u16,
    headers: Headers,
    url: String,
    exchange: Arc<Exchange>,
    /// Whether the body has been read to its end.
    ended: bool,
}

impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("url", &self.url)
            .field("headers", &self.headers)
            .finish()
    }
}

impl Response {
    pub(crate) fn new(head: Head, exchange: Arc<Exchange>) -> Response {
        Response {
            status: head.status,
            headers: head.headers,
            url: head.url,
            exchange,
            ended: false,
        }
    }

    /// A response made here rather than received: what an interceptor
    /// answers from a cache, or a test's.
    pub fn ready(status: u16, headers: Headers, body: Vec<u8>) -> Response {
        let exchange = Exchange::new(None, None);
        exchange.respond(status, headers.clone(), String::new());
        exchange.receive(body);
        exchange.finish();
        Response::new(
            Head {
                status,
                headers,
                url: String::new(),
            },
            exchange,
        )
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    /// Whether the status is 2xx.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    /// The first value of the header `name`.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)
    }

    /// Where it came from, after any redirects.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The media type, without its parameters.
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
            .map(|t| t.split(';').next().unwrap_or(t).trim())
    }

    /// The body's length, where the response says it.
    pub fn content_length(&self) -> Option<u64> {
        self.exchange.length()
    }

    /// The body's next chunk as it comes; `None` at its end.
    pub async fn chunk(&mut self) -> Result<Option<Vec<u8>>> {
        if self.ended {
            return Ok(None);
        }
        let exchange = self.exchange.clone();
        let chunk = poll_fn(|cx| exchange.poll_chunk(cx)).await;
        if !matches!(chunk, Ok(Some(_))) {
            self.ended = true;
        }
        chunk
    }

    /// The whole body.
    pub async fn bytes(mut self) -> Result<Vec<u8>> {
        let mut body =
            Vec::with_capacity(self.content_length().unwrap_or(0).min(64 << 20) as usize);
        while let Some(chunk) = self.chunk().await? {
            if body.is_empty() && body.capacity() < chunk.len() {
                body = chunk;
            } else {
                body.extend_from_slice(&chunk);
            }
        }
        Ok(body)
    }

    /// The whole body as UTF-8 text.
    pub async fn text(self) -> Result<String> {
        String::from_utf8(self.bytes().await?).map_err(|e| Error::Body(e.to_string()))
    }

    /// The whole body as JSON of `T`.
    #[cfg(feature = "json")]
    pub async fn json<T: serde::de::DeserializeOwned>(self) -> Result<T> {
        let bytes = self.bytes().await?;
        serde_json::from_slice(&bytes).map_err(|e| Error::Body(e.to_string()))
    }

    /// The whole body as ASUN of `T`: binary where its type says
    /// `application/asun+binary`, else text.
    #[cfg(feature = "asun")]
    pub async fn asun<T>(self) -> Result<T>
    where
        T: for<'de> asun::AsunDecode<'de> + for<'de> asun::AsunDecodeBinary<'de>,
    {
        let binary = self.content_type() == Some(crate::ASUN_BINARY);
        let bytes = self.bytes().await?;
        let decoded = if binary {
            asun::decode_binary(&bytes)
        } else {
            let text = std::str::from_utf8(&bytes).map_err(|e| Error::Body(e.to_string()))?;
            asun::decode(text)
        };
        decoded.map_err(|e| Error::Body(e.to_string()))
    }

    /// The body as ASUN of `Vec<T>`, a row at a time: each row decodes as
    /// soon as its bytes are in, so a long list shows before it has all
    /// come and is never held whole. Each text row is decoded on its own,
    /// so a column whose values change kind from one row to the next (a
    /// number, then a string) is not refused as [`Response::asun`] refuses
    /// it.
    #[cfg(feature = "asun")]
    pub fn asun_rows<T>(self) -> crate::AsunRows<T>
    where
        T: for<'de> asun::AsunDecode<'de> + for<'de> asun::AsunDecodeBinary<'de>,
    {
        crate::AsunRows::new(self)
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl Response {
    /// Writes the body to the file at `path` as it comes, on a thread of
    /// its own, so the app's thread never waits on the disk: beside it
    /// under a `.part` name first, moved over `path` once whole. How many
    /// bytes it wrote; dropped first, it stops the transfer and leaves no
    /// file.
    pub async fn save(self, path: impl AsRef<std::path::Path>) -> Result<u64> {
        use std::sync::Mutex;
        use std::task::{Poll, Waker};

        #[derive(Default)]
        struct Saved {
            finished: bool,
            result: Option<Result<u64>>,
            waker: Option<Waker>,
        }
        /// Stops the transfer where the future goes before the file is whole.
        struct Saving {
            saved: Arc<Mutex<Saved>>,
            exchange: Arc<Exchange>,
        }
        impl Drop for Saving {
            fn drop(&mut self) {
                let saved = self.saved.lock().unwrap_or_else(|e| e.into_inner());
                if !saved.finished {
                    self.exchange.abort(Error::Cancelled);
                }
            }
        }

        let path = path.as_ref().to_owned();
        let saving = Saving {
            saved: Arc::default(),
            exchange: self.exchange.clone(),
        };
        let saved = saving.saved.clone();
        let started = std::thread::Builder::new()
            .name("viso-net save".into())
            .spawn(move || {
                let result = save_to(self, &path);
                let waker = {
                    let mut saved = saved.lock().unwrap_or_else(|e| e.into_inner());
                    saved.finished = true;
                    saved.result = Some(result);
                    saved.waker.take()
                };
                if let Some(waker) = waker {
                    waker.wake();
                }
            });
        if let Err(error) = started {
            return Err(Error::Platform(error.to_string()));
        }
        poll_fn(|cx| {
            let mut saved = saving.saved.lock().unwrap_or_else(|e| e.into_inner());
            match saved.result.take() {
                Some(result) => Poll::Ready(result),
                None => {
                    saved.waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        })
        .await
    }
}

/// The body of `response` into a file beside `path`, then moved over it.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn save_to(mut response: Response, path: &std::path::Path) -> Result<u64> {
    use std::io::Write;

    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = std::path::PathBuf::from(part);
    let disk = |error: std::io::Error| Error::Body(format!("{}: {error}", path.display()));
    let mut file = std::fs::File::create(&part).map_err(disk)?;
    let mut written = 0u64;
    let whole = (|| {
        while let Some(chunk) = crate::block_on(response.chunk())? {
            file.write_all(&chunk).map_err(disk)?;
            written += chunk.len() as u64;
        }
        file.sync_all().map_err(disk)?;
        std::fs::rename(&part, path).map_err(disk)
    })();
    if whole.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    whole.map(|()| written)
}

impl Drop for Response {
    fn drop(&mut self) {
        if !self.ended {
            self.exchange.abort(Error::Cancelled);
        }
    }
}
