//! Access tokens: what lets a participant into a room, signed with the
//! server's API secret. An app's tokens come from its own server, which
//! keeps the secret; this is for that server when it is in Rust, and for
//! tests.

use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use web_time::{SystemTime, UNIX_EPOCH};

/// What a token lets its participant do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoGrants {
    /// The room it is for.
    pub room: String,
    /// Joining it.
    pub room_join: bool,
    /// Publishing tracks.
    pub can_publish: bool,
    /// Subscribing to others' tracks.
    pub can_subscribe: bool,
    /// Sending data.
    pub can_publish_data: bool,
    /// Changing its own name, metadata and attributes.
    pub can_update_own_metadata: bool,
    /// Being in the room unseen by the others.
    pub hidden: bool,
    /// Creating, listing and administering rooms through the server's API.
    pub room_create: bool,
    pub room_list: bool,
    pub room_admin: bool,
}

/// A token being made; [`to_jwt`](Self::to_jwt) signs it.
#[derive(Debug, Clone)]
pub struct AccessToken {
    key: String,
    secret: String,
    identity: String,
    name: String,
    metadata: String,
    attributes: Vec<(String, String)>,
    ttl: Duration,
    grants: VideoGrants,
}

impl AccessToken {
    /// A token of the server's API key `key`, signed with its `secret`,
    /// valid for six hours unless [`ttl`](Self::ttl) says otherwise.
    pub fn new(key: impl Into<String>, secret: impl Into<String>) -> AccessToken {
        AccessToken {
            key: key.into(),
            secret: secret.into(),
            identity: String::new(),
            name: String::new(),
            metadata: String::new(),
            attributes: Vec::new(),
            ttl: Duration::from_secs(6 * 60 * 60),
            grants: VideoGrants::default(),
        }
    }

    /// Who the participant is: unique in the room.
    pub fn identity(mut self, identity: impl Into<String>) -> AccessToken {
        self.identity = identity.into();
        self
    }

    /// The name the others see.
    pub fn name(mut self, name: impl Into<String>) -> AccessToken {
        self.name = name.into();
        self
    }

    /// The participant's metadata, as the others see it.
    pub fn metadata(mut self, metadata: impl Into<String>) -> AccessToken {
        self.metadata = metadata.into();
        self
    }

    /// An attribute of the participant's, as the others see it.
    pub fn attribute(mut self, key: impl Into<String>, value: impl Into<String>) -> AccessToken {
        self.attributes.push((key.into(), value.into()));
        self
    }

    /// How long it is valid from now.
    pub fn ttl(mut self, ttl: Duration) -> AccessToken {
        self.ttl = ttl;
        self
    }

    pub fn grants(mut self, grants: VideoGrants) -> AccessToken {
        self.grants = grants;
        self
    }

    /// The token, signed: a JWT, HS256.
    pub fn to_jwt(&self) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let grants = &self.grants;
        let mut video = Map::new();
        let mut put = |name: &str, on: bool| {
            if on {
                video.insert(name.into(), Value::Bool(true));
            }
        };
        put("roomJoin", grants.room_join);
        put("canPublish", grants.can_publish);
        put("canSubscribe", grants.can_subscribe);
        put("canPublishData", grants.can_publish_data);
        put("canUpdateOwnMetadata", grants.can_update_own_metadata);
        put("hidden", grants.hidden);
        put("roomCreate", grants.room_create);
        put("roomList", grants.room_list);
        put("roomAdmin", grants.room_admin);
        if !grants.room.is_empty() {
            video.insert("room".into(), Value::String(grants.room.clone()));
        }
        let mut claims = json!({
            "iss": self.key,
            "nbf": now,
            "exp": now + self.ttl.as_secs(),
            "video": video,
        });
        let fields = claims.as_object_mut().expect("claims are an object");
        if !self.identity.is_empty() {
            fields.insert("sub".into(), Value::String(self.identity.clone()));
        }
        if !self.name.is_empty() {
            fields.insert("name".into(), Value::String(self.name.clone()));
        }
        if !self.metadata.is_empty() {
            fields.insert("metadata".into(), Value::String(self.metadata.clone()));
        }
        if !self.attributes.is_empty() {
            let attributes = self
                .attributes
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect();
            fields.insert("attributes".into(), Value::Object(attributes));
        }
        let header = base64url(br#"{"alg":"HS256","typ":"JWT"}"#);
        let body = base64url(claims.to_string().as_bytes());
        let signed = format!("{header}.{body}");
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(self.secret.as_bytes())
            .expect("HMAC takes a key of any length");
        mac.update(signed.as_bytes());
        let signature = base64url(&mac.finalize().into_bytes());
        format!("{signed}.{signature}")
    }
}

/// `bytes` in base64url, unpadded, as JWTs have it.
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_pads_nothing_and_uses_the_url_alphabet() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(b"foob"), "Zm9vYg");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn a_token_carries_its_claims_and_a_signature_of_them() {
        let token = AccessToken::new("key", "secret")
            .identity("ada")
            .name("Ada")
            .grants(VideoGrants {
                room: "lab".into(),
                room_join: true,
                ..VideoGrants::default()
            })
            .to_jwt();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], base64url(br#"{"alg":"HS256","typ":"JWT"}"#));
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(b"secret").unwrap();
        mac.update(format!("{}.{}", parts[0], parts[1]).as_bytes());
        assert_eq!(parts[2], base64url(&mac.finalize().into_bytes()));
        let body = decode(parts[1]);
        let claims: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(claims["iss"], "key");
        assert_eq!(claims["sub"], "ada");
        assert_eq!(claims["name"], "Ada");
        assert_eq!(claims["video"]["room"], "lab");
        assert_eq!(claims["video"]["roomJoin"], true);
        assert!(claims["video"].get("canPublish").is_none());
        let (nbf, exp) = (
            claims["nbf"].as_u64().unwrap(),
            claims["exp"].as_u64().unwrap(),
        );
        assert_eq!(exp - nbf, 6 * 60 * 60);
    }

    fn decode(text: &str) -> Vec<u8> {
        let value = |c: u8| match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            _ => 63,
        };
        let mut out = Vec::new();
        for chunk in text.as_bytes().chunks(4) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, c)| n | u32::from(value(*c)) << (18 - 6 * i));
            for i in 0..chunk.len() - 1 {
                out.push((n >> (16 - 8 * i)) as u8);
            }
        }
        out
    }
}
