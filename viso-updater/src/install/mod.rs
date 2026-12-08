//! Putting a verified package in the place of the app: the disk image's
//! `.app` over the bundle on macOS, the archive's files over the
//! program's on Windows and Linux.

mod archive;
#[cfg(target_os = "macos")]
mod macos;

use std::path::{Path, PathBuf};

use crate::UpdateError;
use crate::unpack;

pub(crate) use archive::sweep;

/// What a package is, by the name its feed gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A macOS disk image holding the `.app`.
    Dmg,
    /// A zip of the program's directory.
    Zip,
    /// A gzipped tar of the program's directory.
    TarGz,
}

impl Kind {
    /// The kind of the package at `url`, if it is one an app installs.
    pub(crate) fn of(url: &str) -> Option<Kind> {
        let name = url.split(['?', '#']).next().unwrap_or_default();
        let name = name.to_ascii_lowercase();
        if name.ends_with(".dmg") {
            Some(Kind::Dmg)
        } else if name.ends_with(".zip") {
            Some(Kind::Zip)
        } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            Some(Kind::TarGz)
        } else {
            None
        }
    }
}

/// Where the running app is installed, as a package of `kind` replaces it:
/// its `.app` for a disk image, its program's directory for an archive.
pub(crate) fn running_app(kind: Kind) -> Result<PathBuf, UpdateError> {
    let program = std::env::current_exe()
        .map_err(|e| UpdateError::NotInstalled(format!("the program's path: {e}")))?;
    let program = program.canonicalize().unwrap_or(program);
    match kind {
        Kind::Dmg => program
            .ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"))
            .map(Path::to_owned)
            .ok_or_else(|| UpdateError::NotInstalled("the app runs outside its `.app`".into())),
        Kind::Zip | Kind::TarGz => {
            let text = program.to_string_lossy();
            if text.contains("\\WindowsApps\\") {
                return Err(UpdateError::NotInstalled(
                    "an MSIX installation, which Windows updates".into(),
                ));
            }
            program
                .parent()
                .map(Path::to_owned)
                .ok_or_else(|| UpdateError::NotInstalled("the program has no directory".into()))
        }
    }
}

/// Puts the package `file` of `kind` in the place of the app at `at`.
pub(crate) fn install(kind: Kind, file: &Path, at: &Path) -> Result<(), UpdateError> {
    match kind {
        #[cfg(target_os = "macos")]
        Kind::Dmg => macos::install(file, at),
        #[cfg(not(target_os = "macos"))]
        Kind::Dmg => {
            let _ = (file, at);
            Err(UpdateError::Unsupported)
        }
        Kind::Zip | Kind::TarGz => {
            let bytes = std::fs::read(file).map_err(|e| UpdateError::Install(e.to_string()))?;
            let entries = if kind == Kind::Zip {
                unpack::zip_entries(&bytes)
            } else {
                unpack::tar_gz(&bytes)
            }
            .map_err(UpdateError::Install)?;
            archive::install(entries, at)
        }
    }
}

/// Starts the app installed at `at` again: the bundle through Launch
/// Services, else `program` with this run's arguments.
pub(crate) fn relaunch(kind: Kind, at: &Path, program: &Path) -> std::io::Result<()> {
    let mut command = match kind {
        Kind::Dmg => {
            let mut open = std::process::Command::new("/usr/bin/open");
            open.arg("-n").arg(at);
            open
        }
        Kind::Zip | Kind::TarGz => {
            let mut run = std::process::Command::new(program);
            run.args(std::env::args_os().skip(1));
            run
        }
    };
    command.spawn().map(drop)
}
