//! Decodes half a second of a tone in each format, 440 Hz on the left and
//! 660 Hz on the right, through the crate or the platform's decoders.

use viso_audio::Sound;

/// The tone's frequency on `channel`, by its rising zero crossings across
/// the middle of the sound.
fn frequency(sound: &Sound, channel: usize) -> f64 {
    let channels = usize::from(sound.channels());
    let rate = f64::from(sound.sample_rate());
    let samples: Vec<f32> = sound
        .samples()
        .iter()
        .skip(channel)
        .step_by(channels)
        .copied()
        .collect();
    let (from, to) = (samples.len() / 5, samples.len() * 4 / 5);
    let rising: Vec<usize> = (from + 1..to)
        .filter(|&i| samples[i - 1] < 0.0 && samples[i] >= 0.0)
        .collect();
    let (first, last) = (rising[0], rising[rising.len() - 1]);
    (rising.len() - 1) as f64 * rate / (last - first) as f64
}

fn check(name: &str, bytes: &'static [u8]) {
    let sound = match Sound::decode(bytes) {
        Ok(sound) => sound,
        Err(error) => panic!("{name}: {error}"),
    };
    println!(
        "{name}: {} channels at {} Hz, {:?}",
        sound.channels(),
        sound.sample_rate(),
        sound.duration()
    );
    assert_eq!(
        (sound.channels(), sound.sample_rate()),
        (2, 44_100),
        "{name}"
    );
    let seconds = sound.duration().as_secs_f64();
    assert!((0.45..0.6).contains(&seconds), "{name}: {seconds} s");
    for (channel, want) in [(0, 440.0), (1, 660.0)] {
        let got = frequency(&sound, channel);
        assert!(
            (got - want).abs() < want * 0.02,
            "{name}: channel {channel} at {got} Hz"
        );
    }
    let peak = sound.samples().iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!((0.05..=1.0).contains(&peak), "{name}: peak {peak}");
}

#[test]
fn mp3() {
    check("MP3", include_bytes!("sounds/tone.mp3"));
}

#[test]
fn aac_in_mp4() {
    check("AAC in MP4", include_bytes!("sounds/tone.m4a"));
}

#[test]
fn aac_in_adts() {
    check("AAC in ADTS", include_bytes!("sounds/tone.aac"));
}

#[test]
fn flac() {
    check("FLAC", include_bytes!("sounds/tone.flac"));
}

#[test]
fn ogg_vorbis() {
    check("Ogg Vorbis", include_bytes!("sounds/tone.ogg"));
}

#[test]
fn not_a_sound() {
    assert!(Sound::decode(&b"not a sound at all, just some bytes"[..]).is_err());
}
