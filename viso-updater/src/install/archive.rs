//! An archive's files over the program's: each written beside its place
//! first, then swapped in, the one it replaces moved aside, so a failure
//! halfway puts every file back. A running program is moved, never
//! overwritten, which Windows allows; what Windows will not delete while it
//! runs is swept at the next start.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::UpdateError;
use crate::unpack::{Entries, Item};

/// The tags of a file on its way in and on its way out.
const NEW: &str = "viso-new";
const OLD: &str = "viso-old";

/// `target`'s hidden sibling tagged `tag`.
fn sibling(target: &Path, tag: &str) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    target.with_file_name(format!(".{name}.{tag}"))
}

/// The entries below the one directory they all sit in, as `viso package`
/// archives a program: its name changes with each version, the place the
/// user unpacked it does not.
fn below_root(entries: Entries) -> Entries {
    let root = match entries.first() {
        Some((path, _)) => path.split('/').next().unwrap_or_default().to_owned(),
        None => return entries,
    };
    let under = |path: &str| path == root || path.starts_with(&format!("{root}/"));
    let rooted = entries
        .iter()
        .all(|(path, item)| under(path) && (path != &root || *item == Item::Directory))
        && entries.iter().any(|(path, _)| path != &root);
    if !rooted {
        return entries;
    }
    entries
        .into_iter()
        .filter_map(|(path, item)| {
            let rest = path.strip_prefix(&root)?.strip_prefix('/')?.to_owned();
            Some((rest, item))
        })
        .collect()
}

fn failed(at: &Path, error: io::Error) -> UpdateError {
    if error.kind() == io::ErrorKind::PermissionDenied {
        UpdateError::NotWritable(at.to_owned())
    } else {
        UpdateError::Install(format!("{}: {error}", at.display()))
    }
}

/// Writes `entries`, below their root directory, over the files in `dir`.
pub(crate) fn install(entries: Entries, dir: &Path) -> Result<(), UpdateError> {
    let entries = below_root(entries);
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let staging = (|| -> Result<(), UpdateError> {
        for (path, item) in entries {
            let target = dir.join(&path);
            match item {
                Item::Directory => fs::create_dir_all(&target).map_err(|e| failed(&target, e))?,
                Item::File { data, executable } => {
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent).map_err(|e| failed(parent, e))?;
                    }
                    let new = sibling(&target, NEW);
                    let _ = fs::remove_file(&new);
                    fs::write(&new, &data).map_err(|e| failed(&new, e))?;
                    staged.push((new.clone(), target));
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = if executable { 0o755 } else { 0o644 };
                        fs::set_permissions(&new, fs::Permissions::from_mode(mode))
                            .map_err(|e| failed(&new, e))?;
                    }
                    #[cfg(not(unix))]
                    let _ = executable;
                }
                Item::Link(to) => {
                    #[cfg(unix)]
                    {
                        let new = sibling(&target, NEW);
                        let _ = fs::remove_file(&new);
                        std::os::unix::fs::symlink(&to, &new).map_err(|e| failed(&new, e))?;
                        staged.push((new, target));
                    }
                    #[cfg(not(unix))]
                    let _ = to;
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = staging {
        for (new, _) in &staged {
            let _ = fs::remove_file(new);
        }
        return Err(error);
    }

    // Each in its place, the one it replaces aside until all are.
    let mut swapped: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for (i, (new, target)) in staged.iter().enumerate() {
        let old = sibling(target, OLD);
        let had = fs::symlink_metadata(target).is_ok();
        let swap = (|| {
            if had {
                remove_any(&old);
                fs::rename(target, &old)?;
            }
            fs::rename(new, target).inspect_err(|_| {
                if had {
                    let _ = fs::rename(&old, target);
                }
            })
        })();
        if let Err(error) = swap {
            for (target, old) in swapped.iter().rev() {
                match old {
                    Some(old) => {
                        let _ = fs::rename(old, target);
                    }
                    None => {
                        let _ = fs::remove_file(target);
                    }
                }
            }
            for (new, _) in &staged[i..] {
                let _ = fs::remove_file(new);
            }
            return Err(failed(target, error));
        }
        swapped.push((target.clone(), had.then_some(old)));
    }
    for (_, old) in swapped {
        if let Some(old) = old {
            remove_any(&old);
        }
    }
    Ok(())
}

fn remove_any(path: &Path) {
    if fs::remove_file(path).is_err() {
        let _ = fs::remove_dir_all(path);
    }
}

/// Removes what an update left in `dir` and below: the copies it moved
/// aside, which a running program on Windows could not delete, and the new
/// ones an interrupted update did not move in.
pub(crate) fn sweep(dir: &Path) {
    sweep_below(dir, 3);
}

fn sweep_below(dir: &Path, depth: u32) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        let left = name.starts_with('.')
            && (name.ends_with(&format!(".{OLD}")) || name.ends_with(&format!(".{NEW}")));
        if left {
            remove_any(&path);
        } else if depth > 1 && entry.file_type().is_ok_and(|t| t.is_dir()) {
            sweep_below(&path, depth - 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(data: &str, executable: bool) -> Item {
        Item::File {
            data: data.as_bytes().to_vec(),
            executable,
        }
    }

    #[test]
    fn the_archive_s_files_take_the_place_of_the_program_s() {
        let dir = std::env::temp_dir().join(format!("viso-updater-archive-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("share")).unwrap();
        fs::write(dir.join("notes"), "1.0").unwrap();
        fs::write(dir.join("user.cfg"), "mine").unwrap();
        let entries = vec![
            ("notes-1.1.0-x86_64".into(), Item::Directory),
            ("notes-1.1.0-x86_64/notes".into(), file("1.1", true)),
            (
                "notes-1.1.0-x86_64/share/notes.png".into(),
                file("png", false),
            ),
        ];
        install(entries, &dir).unwrap();
        assert_eq!(fs::read_to_string(dir.join("notes")).unwrap(), "1.1");
        assert_eq!(
            fs::read_to_string(dir.join("share/notes.png")).unwrap(),
            "png"
        );
        // What the archive does not hold is left alone.
        assert_eq!(fs::read_to_string(dir.join("user.cfg")).unwrap(), "mine");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join("notes"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        let mut names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["notes", "share", "user.cfg"]);

        fs::write(dir.join(".notes.viso-old"), "left").unwrap();
        sweep(&dir);
        assert!(!dir.join(".notes.viso-old").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn entries_not_in_one_directory_are_taken_as_they_are() {
        let flat = vec![
            ("a".into(), file("", false)),
            ("b/c".into(), file("", false)),
        ];
        assert_eq!(below_root(flat.clone()), flat);
        let one = vec![("run".into(), file("", true))];
        assert_eq!(below_root(one.clone()), one);
    }
}
