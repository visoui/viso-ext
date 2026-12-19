# viso-updater

[![crates.io](https://img.shields.io/crates/v/viso-updater.svg)](https://crates.io/crates/viso-updater)
[![docs.rs](https://docs.rs/viso-updater/badge.svg)](https://docs.rs/viso-updater)
[![license](https://img.shields.io/crates/l/viso-updater.svg)](#license)

Self-updates for Viso desktop apps. The app checks the feed it was built
with, downloads the package for its machine when the feed offers a newer
version, checks that it is the one the project signed, and puts it in the
place of the installed app. The new version runs from the next start.

```rust
let Some(updater) = viso_updater::Updater::from_build() else {
    return; // the project has no `[package.update]`
};
if let Some(update) = updater.check().await? {
    show(update.version(), update.notes());
    let downloaded = update.download_with(|got, of| progress(got, of)).await?;
    downloaded.install().await?.restart();
}
```

## Releasing an update

Make the project's key once, and name the feed in `Viso.toml`:

```bash
viso updater keygen
```

```toml
[package.update]
feed = "https://example.com/notes/update.json"
public_key = "WMbijmNn6dZQXunA6b/2bG8t1/ljjvDRhHMWIU2XMu4="
```

Keep the secret it prints out of the repository. Where releases are
packaged, put it in `VISO_UPDATE_SIGNING_KEY`. Then `viso package` writes a
signed `update.json` beside each desktop package. Merge them into the feed
and upload the feed with the packages beside it:

```bash
viso updater feed mac/update.json win/update.json linux/update.json \
    --notes "Faster sync" --out site/notes/update.json
```

## What is checked

The feed's URL, the public key and the version (`package.version`) are
built into the app. The app installs a package only if all of these hold:

- its entry carries an Ed25519 signature that verifies against the key;
- its download has the size and SHA-256 the signature covers;
- its version is newer than the app's own. A pre-release counts as older
  than its release.

## Platforms

- **macOS**: the disk image is attached out of sight. Its `.app` is copied
  beside the installed one with `ditto` and the two are swapped. If the
  swap fails, the old bundle is put back.
- **Windows** and **Linux**: the archive's files replace the program's, in
  the folder it was unpacked to. Files the archive does not hold, such as
  the user's, are left alone. Each new file is written beside its place
  before any is swapped in, and a failure puts every file back. A running
  program is moved aside, never overwritten. Whatever Windows will not
  delete while the program runs is removed at the next start.
- An MSIX install is updated by Windows. A phone's or the web's app is
  updated by its store.

An app in a folder the user cannot write fails with `NotWritable`.

## `.vs` views

With the `dsl` feature, the `viso::updater` library gives a view the same
steps: `check`, `install`, `next_progress` and `restart`. See the `dsl`
module.

## Installation

```toml
[dependencies]
viso-updater = "0.3"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
