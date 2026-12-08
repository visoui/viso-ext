//! What this device codes and decodes as live streams, asked of the
//! platform once.

use std::sync::OnceLock;

use crate::Codec;

/// Where a codec's work is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// A hardware codec: fast, and light on power.
    Hardware,
    /// A software codec: the platform's, or this crate's own for VP8.
    Software,
}

/// What this device does with a codec's streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Support {
    /// A [`StreamEncoder`](crate::StreamEncoder) codes it, here.
    pub encode: Option<Engine>,
    /// A [`StreamDecoder`](crate::StreamDecoder) decodes it, here.
    pub decode: Option<Engine>,
}

/// What this device does with `codec`'s streams: H.264, HEVC and AV1 as
/// the platform codes them, asked of it the first time, the answer kept;
/// VP8 decoded in software everywhere, never encoded; no other.
pub fn support(codec: Codec) -> Support {
    static PROBED: [OnceLock<Support>; 3] = [const { OnceLock::new() }; 3];
    let at = match codec {
        Codec::H264 => 0,
        Codec::Hevc => 1,
        Codec::Av1 => 2,
        Codec::Vp8 => {
            return Support {
                encode: None,
                decode: Some(Engine::Software),
            };
        }
        _ => return Support::default(),
    };
    *PROBED[at].get_or_init(|| Support {
        encode: crate::encode::probe(codec),
        decode: crate::decode::probe(codec),
    })
}
