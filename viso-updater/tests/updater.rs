//! The check, the download and the install, against a mock server and in
//! a scratch folder.

#![cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]

mod support;

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use viso_net::{Client, Method, Mock, Reply, block_on};
use viso_updater::{UpdateError, Updater};

const FEED: &str = "https://example.com/notes/update.json";
const TARGET: &str = "linux-x86_64";

fn updater(mock: &Mock, version: &str) -> Updater {
    Updater::new(FEED, &support::public(), version)
        .unwrap()
        .client(Client::builder().transport(mock.clone()).build())
        .target(TARGET)
}

fn serving(feed: String, package: Vec<u8>) -> Mock {
    Mock::new()
        .on(Method::Get, "/notes/update.json", move |_| {
            Reply::new(200).body("application/json", feed.clone())
        })
        .on(Method::Get, "/notes/notes-1.2.0.tar.gz", move |_| {
            Reply::new(200).body("application/gzip", package.clone())
        })
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("viso-updater-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A tar.gz of `notes-1.2.0/notes` holding `program`.
fn archive(program: &[u8]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (name, flag, data) in [
        ("notes-1.2.0/", b'5', &[][..]),
        ("notes-1.2.0/notes", b'0', program),
    ] {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000755");
        h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
        h[156] = flag;
        h[257..263].copy_from_slice(b"ustar\0");
        tar.extend_from_slice(&h);
        tar.extend_from_slice(data);
        tar.extend(std::iter::repeat_n(0, (512 - data.len() % 512) % 512));
    }
    tar.extend_from_slice(&[0; 1024]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&tar).unwrap();
    gz.finish().unwrap()
}

#[test]
fn a_newer_signed_version_is_offered_and_installed() {
    let package = archive(b"#!/bin/sh\necho 1.2.0\n");
    let feed = support::feed(
        "1.2.0",
        TARGET,
        "notes-1.2.0.tar.gz",
        &package,
        &support::key(),
    );
    let mock = serving(feed, package);
    let update = block_on(updater(&mock, "1.1.0").check())
        .unwrap()
        .expect("an update");
    assert_eq!((update.version(), update.notes()), ("1.2.0", "Faster sync"));

    let reports = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = reports.clone();
    let downloaded =
        block_on(update.download_with(move |got, of| seen.lock().unwrap().push((got, of))))
            .unwrap();
    assert_eq!(
        reports.lock().unwrap().last().map(|r| r.0),
        Some(update.size())
    );
    let file = downloaded.path().to_owned();
    assert!(file.exists());

    let dir = scratch("install");
    fs::write(dir.join("notes"), "1.1.0").unwrap();
    fs::write(dir.join("notes.cfg"), "mine").unwrap();
    let installed = block_on(downloaded.install_at(&dir)).unwrap();
    assert_eq!(installed.path(), dir);
    assert_eq!(
        fs::read_to_string(dir.join("notes")).unwrap(),
        "#!/bin/sh\necho 1.2.0\n"
    );
    assert_eq!(fs::read_to_string(dir.join("notes.cfg")).unwrap(), "mine");
    assert!(!file.exists(), "the download is deleted once installed");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn only_a_newer_version_for_this_machine_is_offered() {
    let package = archive(b"x");
    let feed = support::feed(
        "1.2.0",
        TARGET,
        "notes-1.2.0.tar.gz",
        &package,
        &support::key(),
    );
    let mock = serving(feed.clone(), package.clone());
    assert!(block_on(updater(&mock, "1.2.0").check()).unwrap().is_none());
    assert!(
        block_on(updater(&mock, "1.3.0-beta.1").check())
            .unwrap()
            .is_none()
    );
    let other = updater(&mock, "1.0.0").target("windows-x86_64");
    assert!(block_on(other.check()).unwrap().is_none());
}

#[test]
fn what_the_project_did_not_sign_is_refused() {
    let package = archive(b"x");
    let stranger = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let feed = support::feed("1.2.0", TARGET, "notes-1.2.0.tar.gz", &package, &stranger);
    let mock = serving(feed, package.clone());
    assert!(matches!(
        block_on(updater(&mock, "1.0.0").check()),
        Err(UpdateError::BadSignature)
    ));

    // Signed, but another package comes down.
    let feed = support::feed(
        "1.2.0",
        TARGET,
        "notes-1.2.0.tar.gz",
        &package,
        &support::key(),
    );
    let mock = serving(feed, archive(b"tampered"));
    let update = block_on(updater(&mock, "1.0.0").check()).unwrap().unwrap();
    assert!(matches!(
        block_on(update.download()),
        Err(UpdateError::Corrupt)
    ));

    let mock = Mock::new().on(Method::Get, "/notes/update.json", |_| {
        Reply::new(200).text("{}")
    });
    assert!(matches!(
        block_on(updater(&mock, "1.0.0").check()),
        Err(UpdateError::Feed(_))
    ));
    assert!(matches!(
        Updater::new(FEED, "short", "1.0.0"),
        Err(UpdateError::InvalidKey)
    ));
}

/// The disk image's `.app` takes the place of the installed one.
#[cfg(target_os = "macos")]
#[test]
fn a_disk_image_s_app_replaces_the_bundle() {
    use std::process::Command;

    let dir = scratch("dmg");
    let bundle = |root: &std::path::Path, version: &str| {
        let macos = root.join("Notes.app/Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        fs::write(macos.join("notes"), version).unwrap();
    };
    let image = dir.join("image");
    bundle(&image, "1.2.0");
    let dmg = dir.join("notes-1.2.0.dmg");
    let made = Command::new("hdiutil")
        .args([
            "create",
            "-quiet",
            "-fs",
            "HFS+",
            "-volname",
            "Notes",
            "-format",
            "UDZO",
            "-srcfolder",
        ])
        .arg(&image)
        .arg(&dmg)
        .status()
        .unwrap();
    assert!(made.success());
    let package = fs::read(&dmg).unwrap();
    let installed = dir.join("Applications");
    bundle(&installed, "1.1.0");

    let feed = support::feed(
        "1.2.0",
        "macos-aarch64",
        "notes-1.2.0.dmg",
        &package,
        &support::key(),
    );
    let mock = Mock::new()
        .on(Method::Get, "/notes/update.json", move |_| {
            Reply::new(200).text(feed.clone())
        })
        .on(Method::Get, "/notes/notes-1.2.0.dmg", move |_| {
            Reply::new(200).body("application/x-apple-diskimage", package.clone())
        });
    let update = block_on(updater(&mock, "1.1.0").target("macos-aarch64").check())
        .unwrap()
        .unwrap();
    let downloaded = block_on(update.download()).unwrap();
    let app = installed.join("Notes.app");
    block_on(downloaded.install_at(&app)).unwrap();
    assert_eq!(
        fs::read_to_string(app.join("Contents/MacOS/notes")).unwrap(),
        "1.2.0"
    );
    let left: Vec<_> = fs::read_dir(&installed)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["Notes.app"]);
    fs::remove_dir_all(&dir).unwrap();
}
