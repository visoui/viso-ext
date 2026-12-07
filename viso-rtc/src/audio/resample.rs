//! Rate conversion for a call's sound: the device's rate to the codec's
//! 48 kHz and back, mono. A windowed-sinc filter in as many phases as the
//! ratio's numerator needs, each output sample the sum of a fixed number
//! of input samples, so the cost per sample is the same at every ratio.

/// Input samples each output sample is made of.
const TAPS: usize = 32;

/// The most phases a filter has: a ratio needing more is taken as the
/// nearest with this many, a pitch error of well under a hundredth of a
/// semitone.
const MAX_PHASES: usize = 1024;

/// The Kaiser window's shape: stopband some 80 dB down.
const BETA: f64 = 8.0;

/// How much of the narrower band passes: the rest is the filter's
/// transition, above what voice needs.
const PASSBAND: f64 = 0.92;

pub(crate) struct Resampler {
    up: usize,
    down: usize,
    /// The filter, phase by phase, each [`TAPS`] long, newest input last.
    filter: Vec<f32>,
    /// The input not yet used up, the last `TAPS - 1` samples before it
    /// first.
    held: Vec<f32>,
    /// The input sample the next output is at, in `held`.
    at: usize,
    /// The phase between it and the next, in `up`ths of a sample.
    phase: usize,
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// The zeroth-order modified Bessel function of the first kind.
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x / 2.0;
    for k in 1..64 {
        term *= half / f64::from(k);
        sum += term * term;
        if term * term < sum * 1e-17 {
            break;
        }
    }
    sum
}

impl Resampler {
    /// Converts from `from` frames a second to `to`.
    pub(crate) fn new(from: u32, to: u32) -> Resampler {
        let (from, to) = (from.max(1) as usize, to.max(1) as usize);
        let common = gcd(from, to);
        let (mut up, mut down) = (to / common, from / common);
        if up > MAX_PHASES {
            down = ((down as f64 * MAX_PHASES as f64 / up as f64).round() as usize).max(1);
            up = MAX_PHASES;
        }
        let filter = if up == 1 && down == 1 {
            Vec::new()
        } else {
            design(up, down)
        };
        Resampler {
            up,
            down,
            filter,
            held: vec![0.0; TAPS - 1],
            at: TAPS - 1,
            phase: 0,
        }
    }

    /// Whether it passes its input as it is.
    pub(crate) fn is_identity(&self) -> bool {
        self.filter.is_empty()
    }

    /// The output samples `input` more of it gives, at most: room to keep
    /// for [`process`](Self::process).
    pub(crate) fn output_for(&self, input: usize) -> usize {
        (self.held.len() + input).saturating_sub(self.at) * self.up / self.down + 2
    }

    /// Converts `input`, appending what it gives to `output`. With room
    /// kept in `output` for it, allocates nothing once warmed up.
    pub(crate) fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        if self.is_identity() {
            output.extend_from_slice(input);
            return;
        }
        self.held.extend_from_slice(input);
        while self.at < self.held.len() {
            let window = &self.held[self.at + 1 - TAPS..=self.at];
            let taps = &self.filter[self.phase * TAPS..(self.phase + 1) * TAPS];
            let sample = window.iter().zip(taps).map(|(x, h)| x * h).sum();
            output.push(sample);
            self.phase += self.down;
            self.at += self.phase / self.up;
            self.phase %= self.up;
        }
        // Keep what the next outputs need: the samples before the next one,
        // which may be past those held where the rate goes down.
        let keep_from = (self.at + 1 - TAPS).min(self.held.len());
        self.held.drain(..keep_from);
        self.at -= keep_from;
    }
}

/// The filter for a ratio of `up` to `down`: a low-pass at the narrower of
/// the two rates' bands, as `up` phases.
fn design(up: usize, down: usize) -> Vec<f32> {
    let length = TAPS * up;
    // The cutoff in cycles per sample at `up` times the input rate.
    let cutoff = 0.5 * PASSBAND * (up as f64 / down as f64).min(1.0) / up as f64;
    let middle = (length - 1) as f64 / 2.0;
    let norm = bessel_i0(BETA);
    let prototype: Vec<f64> = (0..length)
        .map(|n| {
            let t = n as f64 - middle;
            let sinc = if t == 0.0 {
                2.0 * cutoff
            } else {
                (2.0 * std::f64::consts::PI * cutoff * t).sin() / (std::f64::consts::PI * t)
            };
            let r = t / (middle + 1.0);
            let window = bessel_i0(BETA * (1.0 - r * r).max(0.0).sqrt()) / norm;
            sinc * window
        })
        .collect();
    // Phase `p`'s taps are every `up`th of the prototype from `p`, newest
    // input last; each sums to one, so a constant passes as it is.
    let mut filter = vec![0.0f32; length];
    for phase in 0..up {
        let taps: Vec<f64> = (0..TAPS)
            .map(|j| prototype[phase + (TAPS - 1 - j) * up])
            .collect();
        let sum: f64 = taps.iter().sum();
        for (j, tap) in taps.iter().enumerate() {
            filter[phase * TAPS + j] = (tap / sum) as f32;
        }
    }
    filter
}

#[cfg(test)]
mod tests {
    use super::Resampler;

    fn sine(rate: u32, hz: f64, seconds: f64) -> Vec<f32> {
        let n = (f64::from(rate) * seconds) as usize;
        (0..n)
            .map(|i| (0.5 * (std::f64::consts::TAU * hz * i as f64 / f64::from(rate)).sin()) as f32)
            .collect()
    }

    /// How far `got` is from a sine at `hz` fitted to it, in dB under it.
    fn snr(got: &[f32], rate: u32, hz: f64) -> f64 {
        let w = std::f64::consts::TAU * hz / f64::from(rate);
        let (mut s, mut c) = (0.0, 0.0);
        for (i, x) in got.iter().enumerate() {
            s += f64::from(*x) * (w * i as f64).sin();
            c += f64::from(*x) * (w * i as f64).cos();
        }
        let n = got.len() as f64;
        let (a, b) = (2.0 * s / n, 2.0 * c / n);
        let mut signal = 0.0;
        let mut noise = 0.0;
        for (i, x) in got.iter().enumerate() {
            let fit = a * (w * i as f64).sin() + b * (w * i as f64).cos();
            signal += fit * fit;
            noise += (f64::from(*x) - fit).powi(2);
        }
        10.0 * (signal / noise).log10()
    }

    /// Runs `input` through in uneven pieces, as a device gives it.
    fn run(from: u32, to: u32, input: &[f32]) -> Vec<f32> {
        let mut resampler = Resampler::new(from, to);
        let mut out = Vec::new();
        for piece in input.chunks(173) {
            out.reserve(resampler.output_for(piece.len()));
            resampler.process(piece, &mut out);
        }
        out
    }

    #[test]
    fn common_rates_convert_cleanly() {
        for (from, to) in [
            (44_100, 48_000),
            (48_000, 44_100),
            (16_000, 48_000),
            (48_000, 16_000),
            (24_000, 48_000),
            (8_000, 48_000),
            (96_000, 48_000),
        ] {
            let input = sine(from, 1000.0, 1.0);
            let out = run(from, to, &input);
            let expected = input.len() as f64 * f64::from(to) / f64::from(from);
            assert!(
                (out.len() as f64 - expected).abs() <= 2.0,
                "{from}->{to}: {} for {expected}",
                out.len()
            );
            // Past the filter's start, a clean sine at the same pitch.
            let settled = &out[out.len() / 10..];
            let quality = snr(settled, to, 1000.0);
            assert!(quality > 60.0, "{from}->{to}: {quality:.1} dB");
        }
    }

    #[test]
    fn what_the_narrower_band_cannot_hold_is_taken_out() {
        // 20 kHz at 48 kHz has no place at 16 kHz: almost nothing is left.
        let out = run(48_000, 16_000, &sine(48_000, 20_000.0, 0.5));
        let rms = (out[out.len() / 10..].iter().map(|x| x * x).sum::<f32>()
            / (out.len() as f32 * 0.9))
            .sqrt();
        assert!(rms < 0.5 * 0.001, "{rms}");
    }

    #[test]
    fn the_same_rate_passes_as_it_is() {
        let input = sine(48_000, 440.0, 0.1);
        assert_eq!(run(48_000, 48_000, &input), input);
        assert!(Resampler::new(48_000, 48_000).is_identity());
    }

    #[test]
    fn a_constant_stays_constant() {
        let out = run(44_100, 48_000, &vec![0.25; 4410]);
        assert!(out[64..].iter().all(|x| (x - 0.25).abs() < 1e-4));
    }

    #[test]
    fn an_odd_ratio_is_taken_as_the_nearest() {
        let input = sine(44_057, 1000.0, 1.0);
        let out = run(44_057, 48_000, &input);
        assert!((out.len() as f64 - 48_000.0).abs() < 60.0, "{}", out.len());
        // 1024 phases to 940 samples: 48000 / 44057 within 0.02 %.
        let pitch = 1000.0 * 48_000.0 / 44_057.0 * 940.0 / 1024.0;
        assert!(snr(&out[out.len() / 10..], 48_000, pitch) > 60.0);
    }
}
