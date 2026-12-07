//! How a call is set up: the servers it learns its addresses and relays
//! through, and how long it waits for a path.

use std::time::Duration;

/// How a call is set up. The default calls over the networks the device
/// is on, with no server: enough where both sides share a network. Across
/// the internet a call needs a STUN server to learn the address its
/// network shows the world, and a TURN server to relay through where its
/// network lets no other side reach it.
///
/// ```
/// use viso_rtc::{Config, IceServer};
///
/// let config = Config::new()
///     .ice_server(IceServer::new("stun:stun.example.com"))
///     .ice_server(
///         IceServer::new("turn:turn.example.com?transport=udp")
///             .url("turn:turn.example.com?transport=tcp")
///             .credentials("user", "secret"),
///     );
/// ```
#[derive(Debug, Clone)]
pub struct Config {
    pub(crate) servers: Vec<IceServer>,
    pub(crate) policy: IcePolicy,
    pub(crate) timeout: Duration,
    pub(crate) audio_bitrate: u32,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            servers: Vec::new(),
            policy: IcePolicy::All,
            timeout: Duration::from_secs(30),
            audio_bitrate: 32_000,
        }
    }
}

impl Config {
    /// The default setup.
    pub fn new() -> Config {
        Config::default()
    }

    /// Adds a STUN or TURN server, as a browser's `iceServers` takes one.
    pub fn ice_server(mut self, server: IceServer) -> Config {
        self.servers.push(server);
        self
    }

    /// Which candidates the call takes: [`IcePolicy::Relay`] relays
    /// everything through TURN, so the other side learns no address of
    /// this device's.
    pub fn policy(mut self, policy: IcePolicy) -> Config {
        self.policy = policy;
        self
    }

    /// How long the call may look for a path, or be without the one it
    /// had, before it failed: 30 seconds unless set. A call hearing
    /// nothing from the other side for some five seconds is
    /// [`Disconnected`](crate::State::Disconnected) meanwhile.
    pub fn timeout(mut self, timeout: Duration) -> Config {
        self.timeout = timeout;
        self
    }

    /// The most a track of sound is sent at, in bits a second, from
    /// 16 000 to 64 000: 32 000 unless set, clear speech. The call sends
    /// less where its path carries less, down to 16 000, and more again
    /// as it clears.
    pub fn max_audio_bitrate(mut self, bitrate: u32) -> Config {
        self.audio_bitrate = bitrate.clamp(16_000, 64_000);
        self
    }
}

/// A STUN or TURN server, as a browser's `RTCIceServer`: its URLs and,
/// for TURN, the credentials it takes.
///
/// The URLs are `stun:host[:port]`, `turn:host[:port][?transport=udp|tcp]`
/// and `turns:host[:port]`, the ports 3478 and, for `turns:`, 5349 unless
/// given. TURN over TLS, `turns:`, is not carried yet: a server's other
/// URLs serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceServer {
    /// Its URLs, each a way to reach it.
    pub urls: Vec<String>,
    /// The username a TURN server takes.
    pub username: Option<String>,
    /// The password a TURN server takes.
    pub credential: Option<String>,
}

impl IceServer {
    /// A server at `url`.
    pub fn new(url: impl Into<String>) -> IceServer {
        IceServer {
            urls: vec![url.into()],
            username: None,
            credential: None,
        }
    }

    /// Another way to reach it: TURN over TCP beside UDP, say.
    pub fn url(mut self, url: impl Into<String>) -> IceServer {
        self.urls.push(url.into());
        self
    }

    /// The username and password a TURN server takes.
    pub fn credentials(
        mut self,
        username: impl Into<String>,
        credential: impl Into<String>,
    ) -> IceServer {
        self.username = Some(username.into());
        self.credential = Some(credential.into());
        self
    }
}

/// Which candidates a call takes, as a browser's `iceTransportPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IcePolicy {
    /// Every candidate: the device's own addresses, those its network
    /// shows the world, and relays.
    #[default]
    All,
    /// Relays alone, through the TURN servers.
    Relay,
}
