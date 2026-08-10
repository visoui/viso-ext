//! The user's well-known folders, as `xdg-user-dirs` records them in
//! `$XDG_CONFIG_HOME/user-dirs.dirs`.

use std::path::{Path, PathBuf};

use crate::StartLocation;

/// The user's folder for `location`, if it exists.
pub(super) fn folder(location: StartLocation) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)?;
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|c| !c.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let recorded = std::fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
    let (key, fallback) = names(location);
    let folder = lookup(&recorded, key, &home).unwrap_or_else(|| home.join(fallback));
    folder.is_dir().then_some(folder)
}

/// The `user-dirs.dirs` key of `location`, and the folder it names when
/// the file does not record one.
fn names(location: StartLocation) -> (&'static str, &'static str) {
    match location {
        StartLocation::Desktop => ("XDG_DESKTOP_DIR", "Desktop"),
        StartLocation::Documents => ("XDG_DOCUMENTS_DIR", "Documents"),
        StartLocation::Downloads => ("XDG_DOWNLOAD_DIR", "Downloads"),
        StartLocation::Pictures => ("XDG_PICTURES_DIR", "Pictures"),
        StartLocation::Music => ("XDG_MUSIC_DIR", "Music"),
        StartLocation::Videos => ("XDG_VIDEOS_DIR", "Videos"),
    }
}

/// The folder `recorded` gives `key`: lines of `KEY="$HOME/path"` or
/// `KEY="/path"`, the last one winning. A folder that is the home itself
/// means the user disabled it.
fn lookup(recorded: &str, key: &str, home: &Path) -> Option<PathBuf> {
    let value = recorded
        .lines()
        .filter_map(|line| {
            let (name, value) = line.trim().split_once('=')?;
            (name.trim() == key).then_some(value.trim())
        })
        .next_back()?;
    let value = value.strip_prefix('"')?.strip_suffix('"')?;
    let mut text = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => text.extend(chars.next()),
            c => text.push(c),
        }
    }
    let folder = match text.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None if text.starts_with('/') => PathBuf::from(text),
        None => return None,
    };
    (folder != home).then_some(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECORDED: &str = r#"
# This file is written by xdg-user-dirs-update
XDG_DESKTOP_DIR="$HOME/Desktop"
XDG_DOWNLOAD_DIR="$HOME/Téléchargements"
XDG_MUSIC_DIR="/srv/music"
XDG_PICTURES_DIR="$HOME/My \"Pics\""
XDG_VIDEOS_DIR="$HOME/"
XDG_DOCUMENTS_DIR=$HOME/Docs
XDG_DOWNLOAD_DIR="$HOME/Downloads"
"#;

    #[test]
    fn recorded_folders_resolve_against_home() {
        let home = Path::new("/home/me");
        let at = |key| lookup(RECORDED, key, home);
        assert_eq!(at("XDG_DESKTOP_DIR"), Some(home.join("Desktop")));
        assert_eq!(at("XDG_DOWNLOAD_DIR"), Some(home.join("Downloads")));
        assert_eq!(at("XDG_MUSIC_DIR"), Some(PathBuf::from("/srv/music")));
        assert_eq!(at("XDG_PICTURES_DIR"), Some(home.join("My \"Pics\"")));
        // Disabled, unquoted, or missing.
        assert_eq!(at("XDG_VIDEOS_DIR"), None);
        assert_eq!(at("XDG_DOCUMENTS_DIR"), None);
        assert_eq!(at("XDG_TEMPLATES_DIR"), None);
    }
}
