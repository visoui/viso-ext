//! Making speech a little shorter or longer without changing its pitch:
//! one period of it taken out, or played twice, crossfaded where it is
//! most like itself. What the jitter buffer does to keep its delay on
//! target without a click or a gap.

/// The shortest period looked for: 400 Hz.
const SHORTEST: usize = 120;

/// The longest: 66 Hz, and the longest stretch of one go, 15 ms.
const LONGEST: usize = 720;

/// The samples compared at each period tried.
const COMPARED: usize = 240;

/// How like itself a stretch of sound must be for a period to go
/// unheard: voiced speech is well above it, noise well below.
const ALIKE: f32 = 0.8;

/// Below this the sound is near silence, and any stretch of it does.
const QUIET: f32 = 1e-4;

/// The samples a stretch of the longest period needs: fewer stretch the
/// shorter ones alone.
#[cfg(test)]
const NEEDS: usize = 2 * LONGEST + COMPARED;

/// The period in `x` most like itself from its start, and how alike, or
/// `None` where `x` is too short for any.
fn period(x: &[f32]) -> Option<(usize, f32)> {
    // A period is looked for where two of it, and what is compared past
    // it, are there.
    let longest = LONGEST
        .min(x.len() / 2)
        .min(x.len().saturating_sub(COMPARED));
    if longest < SHORTEST {
        return None;
    }
    let head = &x[..COMPARED];
    let head_energy: f32 = head.iter().map(|v| v * v).sum();
    let mut best = (SHORTEST, f32::MIN);
    for lag in SHORTEST..=longest {
        let other = &x[lag..lag + COMPARED];
        let (mut cross, mut energy) = (0.0f32, 0.0f32);
        for (a, b) in head.iter().zip(other) {
            cross += a * b;
            energy += b * b;
        }
        let alike = cross / (head_energy * energy).sqrt().max(1e-12);
        if alike > best.1 {
            best = (lag, alike);
        }
    }
    Some(best)
}

/// The mean power of `x`.
fn power(x: &[f32]) -> f32 {
    x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32
}

/// The period to take out of or add to `x`, where it would go unheard.
fn unheard(x: &[f32]) -> Option<usize> {
    let (lag, alike) = period(x)?;
    let quiet = power(&x[..2 * lag]) < QUIET;
    (alike >= ALIKE || quiet).then_some(lag)
}

/// Writes `x` with one period of it taken out into `out`, answering how
/// many samples shorter it is: none where no period would go unheard.
pub(crate) fn shorten(x: &[f32], out: &mut Vec<f32>) -> usize {
    let Some(lag) = unheard(x) else {
        out.extend_from_slice(x);
        return 0;
    };
    // The first period fades into the second, which is then skipped.
    for n in 0..lag {
        let fade = (n as f32 + 0.5) / lag as f32;
        out.push(x[n] * (1.0 - fade) + x[lag + n] * fade);
    }
    out.extend_from_slice(&x[2 * lag..]);
    lag
}

/// Writes `x` with one period of it played twice into `out`, answering
/// how many samples longer it is: none where no period would go unheard.
pub(crate) fn lengthen(x: &[f32], out: &mut Vec<f32>) -> usize {
    let Some(lag) = unheard(x) else {
        out.extend_from_slice(x);
        return 0;
    };
    // The first period plays, then the second fades back into the first,
    // which plays on from there.
    out.extend_from_slice(&x[..lag]);
    for n in 0..lag {
        let fade = (n as f32 + 0.5) / lag as f32;
        out.push(x[lag + n] * (1.0 - fade) + x[n] * fade);
    }
    out.extend_from_slice(&x[lag..]);
    lag
}

#[cfg(test)]
mod tests {
    use super::{NEEDS, lengthen, shorten};

    /// A voiced sound: a fundamental at `hz` and its harmonics.
    fn voiced(hz: f32, samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|i| {
                let t = i as f32 / 48_000.0;
                (1..=5)
                    .map(|k| (std::f32::consts::TAU * hz * k as f32 * t).sin() / k as f32)
                    .sum::<f32>()
                    * 0.2
            })
            .collect()
    }

    /// The largest step from one sample to the next: a click shows as one
    /// far above the sound's own.
    fn largest_step(x: &[f32]) -> f32 {
        x.windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn voiced_sound_loses_or_gains_a_period_without_a_click() {
        let x = voiced(200.0, NEEDS);
        let smooth = largest_step(&x);
        let mut out = Vec::new();
        let removed = shorten(&x, &mut out);
        // A multiple of the 240-sample period of 200 Hz.
        assert_eq!(removed % 240, 0, "{removed}");
        assert!(removed > 0);
        assert_eq!(out.len(), x.len() - removed);
        assert!(largest_step(&out) < smooth * 1.2);

        let mut out = Vec::new();
        let added = lengthen(&x, &mut out);
        assert_eq!(added % 240, 0, "{added}");
        assert_eq!(out.len(), x.len() + added);
        assert!(largest_step(&out) < smooth * 1.2);
    }

    #[test]
    fn noise_is_left_as_it_is_and_silence_stretches() {
        let mut seed = 1u32;
        let noise: Vec<f32> = (0..NEEDS)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
            })
            .collect();
        let mut out = Vec::new();
        assert_eq!(shorten(&noise, &mut out), 0);
        assert_eq!(out, noise);
        let silence = vec![0.0; NEEDS];
        let mut out = Vec::new();
        assert!(lengthen(&silence, &mut out) > 0);
    }
}
