//! A call's sound through the machine's own devices: the other side's
//! played on the output, and one side's microphone sent. Each is passed
//! over where the machine has no such device, or the microphone is not
//! allowed.

#![cfg(not(target_arch = "wasm32"))]

mod common;

use std::time::{Duration, Instant};

use common::Voice;
use viso_audio::{Direction, PermissionState};
use viso_rtc::{AudioSource, RemoteAudio};

fn has(direction: Direction) -> bool {
    viso_audio::devices()
        .iter()
        .any(|d| d.direction == direction)
}

/// Waits for `audio`, playing on the output, to have played half a
/// second.
fn played(audio: &RemoteAudio) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while audio.stats().decoded < 25 {
        assert!(
            Instant::now() < deadline,
            "nothing was played: {:?}",
            audio.stats()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_other_side_plays_on_the_output() {
    if !has(Direction::Output) {
        eprintln!("no output: passed over");
        return;
    }
    let voice = Voice::new([AudioSource::Samples; 2], |_, text| text.to_owned());
    // Played on the output, silently.
    voice.remote[1].set_volume(0.0);
    let speaking = {
        let audio = voice.local[0].clone();
        std::thread::spawn(move || {
            let block = [0.1f32; 480];
            let start = Instant::now();
            for k in 1..=150u64 {
                let due = start + Duration::from_millis(10 * k);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                audio.push(&block, 48_000);
            }
        })
    };
    played(&voice.remote[1]);
    speaking.join().unwrap();
    voice.peers[0].close();
}

#[test]
fn the_microphone_is_sent() {
    if !has(Direction::Input)
        || !has(Direction::Output)
        || !matches!(
            viso_audio::permission().try_take(),
            Some(Ok(PermissionState::Granted))
        )
    {
        eprintln!("no microphone, or not allowed: passed over");
        return;
    }
    let voice = Voice::new(
        [AudioSource::Microphone, AudioSource::Samples],
        |_, text| text.to_owned(),
    );
    voice.remote[1].set_volume(0.0);
    played(&voice.remote[1]);
    // A second track from the microphone shares its stream.
    let more = voice.peers[0].add_audio(AudioSource::Microphone).unwrap();
    more.set_muted(true);
    assert_eq!(more.level(), 0.0);
    voice.peers[0].close();
}
