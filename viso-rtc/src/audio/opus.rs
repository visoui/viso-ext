//! Opus, the calls' codec: mono at 48 kHz, 20 ms frames, set for speech
//! over a lossy path.

use std::num::NonZeroU32;

use opus1::{
    Application, Bitrate, Channels, InbandFec, OpusDecoder, OpusEncoder, SampleRate, Signal,
};

use super::jitter::{self, FRAME};

/// What a voice is sent at unless told: clear wideband speech, its
/// in-band FEC within it.
const BITRATE: u32 = 32_000;

/// How hard the encoder works: less on phones, as browsers do there.
const COMPLEXITY: u8 = if cfg!(any(target_os = "android", target_os = "ios")) {
    5
} else {
    9
};

/// The most loss the encoder is told of: past it, more redundancy costs
/// the voice more than it saves.
const MOST_LOSS: u8 = 30;

pub(crate) struct Encoder {
    opus: Box<OpusEncoder>,
    loss: u8,
    bitrate: u32,
}

impl Encoder {
    pub(crate) fn new() -> Encoder {
        let mut opus = Box::new(
            OpusEncoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip)
                .expect("a mono 48 kHz encoder"),
        );
        opus.set_bitrate(Bitrate::BitsPerSecond(
            NonZeroU32::new(BITRATE).expect("a bitrate"),
        ));
        opus.set_vbr(true);
        opus.set_signal(Signal::Voice);
        let _ = opus.set_complexity(COMPLEXITY);
        opus.set_inband_fec(InbandFec::On);
        opus.set_dtx(true);
        Encoder {
            opus,
            loss: 0,
            bitrate: BITRATE,
        }
    }

    /// Encodes at `bitrate` bits a second from the next frame on.
    pub(crate) fn set_bitrate(&mut self, bitrate: u32) {
        if bitrate != self.bitrate
            && let Some(rate) = NonZeroU32::new(bitrate)
        {
            self.bitrate = bitrate;
            self.opus.set_bitrate(Bitrate::BitsPerSecond(rate));
        }
    }

    /// Tells the encoder the share of packets the other side loses, in
    /// percent, for it to send as much redundancy as that asks.
    pub(crate) fn set_loss(&mut self, percent: u8) {
        let percent = percent.min(MOST_LOSS);
        if percent != self.loss {
            self.loss = percent;
            let _ = self.opus.set_packet_loss_perc(percent);
        }
    }

    /// Encodes a frame of [`FRAME`] samples into `packet`, answering its
    /// length: two bytes or less is silence that need not be sent.
    pub(crate) fn encode(&mut self, frame: &[f32], packet: &mut [u8]) -> Option<usize> {
        match self.opus.encode(frame, FRAME, packet) {
            Ok(len) => Some(len),
            Err(error) => {
                log::debug!("viso-rtc: a frame did not encode: {error}");
                None
            }
        }
    }
}

pub(crate) struct Decoder {
    opus: Box<OpusDecoder>,
}

impl Decoder {
    pub(crate) fn new() -> Decoder {
        Decoder {
            opus: Box::new(
                OpusDecoder::new(SampleRate::Hz48000, Channels::Mono)
                    .expect("a mono 48 kHz decoder"),
            ),
        }
    }
}

impl jitter::Decoder for Decoder {
    fn decode(&mut self, packet: &[u8], pcm: &mut [f32]) -> Option<usize> {
        let len = pcm.len();
        self.opus.decode(packet, len, pcm).ok()
    }

    fn conceal(&mut self, pcm: &mut [f32]) {
        let len = pcm.len();
        if self.opus.decode(&[], len, pcm).is_err() {
            pcm.fill(0.0);
        }
    }

    fn recover(&mut self, next: &[u8], pcm: &mut [f32]) -> bool {
        if !opus1::packet::has_lbrr(next).unwrap_or(false) {
            return false;
        }
        let len = pcm.len();
        self.opus.decode_fec(next, len, pcm).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::super::jitter::Decoder as _;
    use super::*;

    /// A voice-like test sound: a few harmonics, rising and falling.
    fn voice(n: usize, at: usize) -> f32 {
        let t = (n + at) as f32 / 48_000.0;
        let envelope = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
        let tone: f32 = (1..=5)
            .map(|k| (2.0 * std::f32::consts::PI * 180.0 * k as f32 * t).sin() / k as f32)
            .sum();
        0.2 * envelope * tone
    }

    #[test]
    fn a_frame_comes_back_as_it_went() {
        let mut encoder = Encoder::new();
        let mut decoder = Decoder::new();
        let mut packet = [0u8; 1500];
        let mut pcm = [0.0f32; 5760];
        let mut sent = Vec::new();
        let mut heard = Vec::new();
        for f in 0..100 {
            let frame: Vec<f32> = (0..FRAME).map(|n| voice(n, f * FRAME)).collect();
            let len = encoder.encode(&frame, &mut packet).unwrap();
            assert!(len > 2 && len < 200, "{len}");
            let got = decoder.decode(&packet[..len], &mut pcm).unwrap();
            assert_eq!(got, FRAME);
            sent.extend_from_slice(&frame);
            heard.extend_from_slice(&pcm[..got]);
        }
        // The codec's delay, then the sound close to what went in.
        let delay = (0..960)
            .max_by(|&a, &b| {
                let dot = |d: usize| -> f32 {
                    sent[..sent.len() - 960]
                        .iter()
                        .zip(&heard[d..])
                        .map(|(x, y)| x * y)
                        .sum()
                };
                dot(a).total_cmp(&dot(b))
            })
            .unwrap();
        let (signal, noise) = sent[960..sent.len() - 960]
            .iter()
            .zip(&heard[960 + delay..])
            .fold((0.0, 0.0), |(s, e), (x, y)| {
                (s + x * x, e + (x - y).powi(2))
            });
        let snr = 10.0 * (signal / noise).log10();
        assert!(snr > 8.0, "{snr} dB at {delay}");
    }

    #[test]
    fn silence_is_left_out_and_loss_recovered() {
        let mut encoder = Encoder::new();
        encoder.set_loss(10);
        let mut packet = [0u8; 1500];
        let silence = [0.0f32; FRAME];
        let lengths: Vec<usize> = (0..50)
            .map(|_| encoder.encode(&silence, &mut packet).unwrap())
            .collect();
        assert!(
            lengths.iter().filter(|&&n| n <= 2).count() > 30,
            "{lengths:?}"
        );

        let mut decoder = Decoder::new();
        let mut pcm = [0.0f32; FRAME];
        let mut recovered = 0;
        let mut last = Vec::new();
        for f in 0..50 {
            let frame: Vec<f32> = (0..FRAME).map(|n| voice(n, f * FRAME)).collect();
            let len = encoder.encode(&frame, &mut packet).unwrap();
            if f % 5 == 4 {
                recovered += usize::from(decoder.recover(&packet[..len], &mut pcm));
            }
            last = packet[..len].to_vec();
            if f % 5 != 3 {
                decoder.decode(&last, &mut pcm).unwrap();
            }
        }
        decoder.conceal(&mut pcm);
        assert!(!last.is_empty());
        assert!(recovered >= 5, "{recovered}");
    }
}
