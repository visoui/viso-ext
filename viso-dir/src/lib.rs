//! A small library for locating platform-specific user directories.
//!
//! It provides paths for configuration, cache, data, and other user-accessible
//! files across Linux, Redox, Windows (Vista and later), and macOS.
//!
//! The API is intentionally minimal, with three structs, four factory functions,
//! and simple getters.
//!
//! Directory locations are determined using the conventions and mechanisms
//! provided by each platform.
//!
//! - [Standard Directories](https://developer.apple.com/library/content/documentation/FileManagement/Conceptual/FileSystemProgrammingGuide/FileSystemOverview/FileSystemOverview.html#//apple_ref/doc/uid/TP40010672-CH2-SW6) on macOS.
//! - [Folders](https://msdn.microsoft.com/en-us/library/windows/desktop/bb776911(v=vs.85).aspx) system on Windows, and
//! - [XDG directory](https://standards.freedesktop.org/basedir-spec/basedir-spec-latest.html) and the [XDG user directory](https://www.freedesktop.org/wiki/Software/xdg-user-dirs/) specifications on Linux,
//!

#![deny(missing_docs)]

#[cfg(target_os = "android")]
extern crate jni;

use std::path::Path;
use std::path::PathBuf;

#[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
mod sys_paths;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as sys;
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use apple as sys;
#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
use android as sys;
#[cfg(target_arch = "wasm32")]
mod wasm;
#[cfg(target_arch = "wasm32")]
use wasm as sys;
#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
mod linux;
#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32"
)))]
use linux as sys;

/// `BaseDirs` provides paths to standard user directories defined by the operating system.
///
/// Use ProjectDirs instead when you need cache, config, or data directories
/// for a specific application or project.
///
/// # Examples
///
/// ```
/// use viso_dir::BaseDirs;
/// if let Some(base_dirs) = BaseDirs::new() {
///     base_dirs.config_dir();
///     // macOS:   /Users/YourDevice/Library/Application Support
///     // Linux:   /home/yourdevice/.config
///     // Windows: C:\Users\YourDevice\AppData\Roaming
/// }
/// ```
#[derive(Debug, Clone)]
pub struct BaseDirs {
    home_dir: PathBuf,
    cache_dir: PathBuf,
    config_dir: PathBuf,
    config_local_dir: PathBuf,
    data_dir: PathBuf,
    data_local_dir: PathBuf,
    executable_dir: Option<PathBuf>,
    preference_dir: PathBuf,
    runtime_dir: Option<PathBuf>,
    state_dir: Option<PathBuf>,
}

/// `UserDirs` provides paths to standard user-facing directories defined by the operating system.
///
/// # Examples
///
/// ```
/// use viso_dir::UserDirs;
/// if let Some(user_dirs) = UserDirs::new() {
///     user_dirs.audio_dir();
///     // macOS:   /Users/YourDevice/Music
///     // Linux:   /home/yourdevice/Music
///     // Windows: C:\Users\YourDevice\Music
/// }
/// ```
#[derive(Debug, Clone)]
pub struct UserDirs {
    // home directory
    home_dir: PathBuf,

    // user directories
    audio_dir: Option<PathBuf>,
    desktop_dir: Option<PathBuf>,
    document_dir: Option<PathBuf>,
    download_dir: Option<PathBuf>,
    font_dir: Option<PathBuf>,
    picture_dir: Option<PathBuf>,
    public_dir: Option<PathBuf>,
    template_dir: Option<PathBuf>,
    // trash_dir:    PathBuf,
    video_dir: Option<PathBuf>,
}

/// `ProjectDirs` computes the location of cache, config or data directories for a specific application,
/// which are derived from the standard directories and the name of the project/organization.
///
/// # Examples
///
/// All examples on this page are computed with a user named _YourDevice_,
/// and a `ProjectDirs` struct created with `ProjectDirs::from("com", "Foo Corp", "Bar App")`.
///
/// ```
/// use viso_dir::ProjectDirs;
/// if let Some(proj_dirs) = ProjectDirs::from("com", "Foo Corp",  "Bar App") {
///     proj_dirs.config_dir();
///     // macOS:   /Users/YourDevice/Library/Application Support/com.Foo-Corp.Bar-App
///     // Linux:   /home/yourdevice/.config/barapp
///     // Windows: C:\Users\YourDevice\AppData\Roaming\Foo Corp\Bar App
/// }
/// ```
#[derive(Debug, Clone)]
pub struct ProjectDirs {
    project_path: PathBuf,

    // base directories
    cache_dir: PathBuf,
    config_dir: PathBuf,
    config_local_dir: PathBuf,
    data_dir: PathBuf,
    data_local_dir: PathBuf,
    preference_dir: PathBuf,
    runtime_dir: Option<PathBuf>,
    state_dir: Option<PathBuf>,
}

impl BaseDirs {
    /// Creates a `BaseDirs` struct which holds the paths to user-invisible directories for cache, config, etc. data on the system.
    ///
    /// The returned value depends on the operating system and is either
    /// - `Some`, containing a snapshot of the state of the system's paths at the time `new()` was invoked, or
    /// - `None`, if no valid home directory path could be retrieved from the operating system.
    ///
    /// To determine whether a system provides a valid `$HOME` path, the following rules are applied:
    ///
    /// ### Linux and macOS:
    ///
    /// - Use `$HOME` if it is set and not empty.
    /// - If `$HOME` is not set or empty, then the function `getpwuid_r` is used to determine
    ///   the home directory of the current user.
    /// - If `getpwuid_r` lacks an entry for the current user id or the home directory field is empty,
    ///   then the function returns `None`.
    ///
    /// ### Windows:
    ///
    /// - Retrieve the user profile folder using `SHGetKnownFolderPath`.
    /// - If this fails, then the function returns `None`.
    ///
    /// _Note:_ This logic differs from [`std::env::home_dir`],
    /// which works incorrectly on Linux, macOS and Windows.
    ///
    /// [`std::env::home_dir`]: https://doc.rust-lang.org/std/env/fn.home_dir.html
    pub fn new() -> Option<BaseDirs> {
        sys::base_dirs()
    }
    /// Returns the path to the user's home directory.
    ///
    /// |Platform | Value                | Example        |
    /// | ------- | -------------------- | -------------- |
    /// | Linux   | `$HOME`              | /home/yourdevice    |
    /// | macOS   | `$HOME`              | /Users/YourDevice   |
    /// | Windows | `{FOLDERID_Profile}` | C:\Users\YourDevice |
    pub fn home_dir(&self) -> &Path {
        self.home_dir.as_path()
    }
    /// Returns the path to the user's cache directory.
    ///
    /// |Platform | Value                               | Example                      |
    /// | ------- | ----------------------------------- | ---------------------------- |
    /// | Linux   | `$XDG_CACHE_HOME` or `$HOME`/.cache | /home/yourdevice/.cache           |
    /// | macOS   | `$HOME`/Library/Caches              | /Users/YourDevice/Library/Caches  |
    /// | Windows | `{FOLDERID_LocalAppData}`           | C:\Users\YourDevice\AppData\Local |
    pub fn cache_dir(&self) -> &Path {
        self.cache_dir.as_path()
    }
    /// Returns the path to the user's config directory.
    ///
    /// |Platform | Value                                 | Example                                  |
    /// | ------- | ------------------------------------- | ---------------------------------------- |
    /// | Linux   | `$XDG_CONFIG_HOME` or `$HOME`/.config | /home/yourdevice/.config                      |
    /// | macOS   | `$HOME`/Library/Application Support   | /Users/YourDevice/Library/Application Support |
    /// | Windows | `{FOLDERID_RoamingAppData}`           | C:\Users\YourDevice\AppData\Roaming           |
    pub fn config_dir(&self) -> &Path {
        self.config_dir.as_path()
    }
    /// Returns the path to the user's local config directory.
    ///
    /// |Platform | Value                                 | Example                                  |
    /// | ------- | ------------------------------------- | ---------------------------------------- |
    /// | Linux   | `$XDG_CONFIG_HOME` or `$HOME`/.config | /home/yourdevice/.config                      |
    /// | macOS   | `$HOME`/Library/Application Support   | /Users/YourDevice/Library/Application Support |
    /// | Windows | `{FOLDERID_LocalAppData}`           | C:\Users\YourDevice\AppData\Local               |
    pub fn config_local_dir(&self) -> &Path {
        self.config_local_dir.as_path()
    }
    /// Returns the path to the user's data directory.
    ///
    /// |Platform | Value                                    | Example                                  |
    /// | ------- | ---------------------------------------- | ---------------------------------------- |
    /// | Linux   | `$XDG_DATA_HOME` or `$HOME`/.local/share | /home/yourdevice/.local/share                 |
    /// | macOS   | `$HOME`/Library/Application Support      | /Users/YourDevice/Library/Application Support |
    /// | Windows | `{FOLDERID_RoamingAppData}`              | C:\Users\YourDevice\AppData\Roaming           |
    pub fn data_dir(&self) -> &Path {
        self.data_dir.as_path()
    }
    /// Returns the path to the user's local data directory.
    ///
    /// |Platform | Value                                    | Example                                  |
    /// | ------- | ---------------------------------------- | ---------------------------------------- |
    /// | Linux   | `$XDG_DATA_HOME` or `$HOME`/.local/share | /home/yourdevice/.local/share                 |
    /// | macOS   | `$HOME`/Library/Application Support      | /Users/YourDevice/Library/Application Support |
    /// | Windows | `{FOLDERID_LocalAppData}`                | C:\Users\YourDevice\AppData\Local             |
    pub fn data_local_dir(&self) -> &Path {
        self.data_local_dir.as_path()
    }
    /// Returns the path to the user's executable directory.
    ///
    /// |Platform | Value                                                            | Example                |
    /// | ------- | ---------------------------------------------------------------- | ---------------------- |
    /// | Linux   | `$XDG_BIN_HOME` or `$XDG_DATA_HOME`/../bin or `$HOME`/.local/bin | /home/yourdevice/.local/bin |
    /// | macOS   | –                                                                | –                      |
    /// | Windows | –                                                                | –                      |
    pub fn executable_dir(&self) -> Option<&Path> {
        self.executable_dir.as_deref()
    }
    /// Returns the path to the user's preference directory.
    ///
    /// |Platform | Value                                 | Example                          |
    /// | ------- | ------------------------------------- | -------------------------------- |
    /// | Linux   | `$XDG_CONFIG_HOME` or `$HOME`/.config | /home/yourdevice/.config              |
    /// | macOS   | `$HOME`/Library/Preferences           | /Users/YourDevice/Library/Preferences |
    /// | Windows | `{FOLDERID_RoamingAppData}`           | C:\Users\YourDevice\AppData\Roaming   |
    pub fn preference_dir(&self) -> &Path {
        self.preference_dir.as_path()
    }
    /// Returns the path to the user's runtime directory.
    ///
    /// |Platform | Value              | Example         |
    /// | ------- | ------------------ | --------------- |
    /// | Linux   | `$XDG_RUNTIME_DIR` | /run/user/1001/ |
    /// | macOS   | –                  | –               |
    /// | Windows | –                  | –               |
    pub fn runtime_dir(&self) -> Option<&Path> {
        self.runtime_dir.as_deref()
    }
    /// Returns the path to the user's state directory.
    ///
    /// The state directory contains data that should be retained between sessions (unlike the runtime
    /// directory), but may not be important/portable enough to be synchronized across machines (unlike
    /// the config/preferences/data directories).
    ///
    /// The returned value depends on the operating system and is either a `Some`, containing a value from the following table, or a `None`.
    ///
    /// |Platform | Value                                     | Example                  |
    /// | ------- | ----------------------------------------- | ------------------------ |
    /// | Linux   | `$XDG_STATE_HOME` or `$HOME`/.local/state | /home/yourdevice/.local/state |
    /// | macOS   | –                                         | –                        |
    /// | Windows | –                                         | –                        |
    pub fn state_dir(&self) -> Option<&Path> {
        self.state_dir.as_deref()
    }
}

impl UserDirs {
    /// Creates a `UserDirs` struct which holds the paths to user-facing directories for audio, font, video, etc. data on the system.
    ///
    /// The returned value depends on the operating system and is either
    /// - `Some`, containing a snapshot of the state of the system's paths at the time `new()` was invoked, or
    /// - `None`, if no valid home directory path could be retrieved from the operating system.
    ///
    /// To determine whether a system provides a valid `$HOME` path, please refer to [`BaseDirs::new`]
    pub fn new() -> Option<UserDirs> {
        sys::user_dirs()
    }
    /// Returns the path to the user's home directory.
    ///
    /// |Platform | Value                | Example        |
    /// | ------- | -------------------- | -------------- |
    /// | Linux   | `$HOME`              | /home/yourdevice    |
    /// | macOS   | `$HOME`              | /Users/YourDevice   |
    /// | Windows | `{FOLDERID_Profile}` | C:\Users\YourDevice |
    pub fn home_dir(&self) -> &Path {
        self.home_dir.as_path()
    }
    /// Returns the path to the user's audio directory.
    ///
    /// |Platform | Value              | Example              |
    /// | ------- | ------------------ | -------------------- |
    /// | Linux   | `XDG_MUSIC_DIR`    | /home/yourdevice/Music    |
    /// | macOS   | `$HOME`/Music      | /Users/YourDevice/Music   |
    /// | Windows | `{FOLDERID_Music}` | C:\Users\YourDevice\Music |
    pub fn audio_dir(&self) -> Option<&Path> {
        self.audio_dir.as_deref()
    }
    /// Returns the path to the user's desktop directory.
    ///
    /// |Platform | Value                | Example                |
    /// | ------- | -------------------- | ---------------------- |
    /// | Linux   | `XDG_DESKTOP_DIR`    | /home/yourdevice/Desktop    |
    /// | macOS   | `$HOME`/Desktop      | /Users/YourDevice/Desktop   |
    /// | Windows | `{FOLDERID_Desktop}` | C:\Users\YourDevice\Desktop |
    pub fn desktop_dir(&self) -> Option<&Path> {
        self.desktop_dir.as_deref()
    }
    /// Returns the path to the user's document directory.
    ///
    /// |Platform | Value                  | Example                  |
    /// | ------- | ---------------------- | ------------------------ |
    /// | Linux   | `XDG_DOCUMENTS_DIR`    | /home/yourdevice/Documents    |
    /// | macOS   | `$HOME`/Documents      | /Users/YourDevice/Documents   |
    /// | Windows | `{FOLDERID_Documents}` | C:\Users\YourDevice\Documents |
    pub fn document_dir(&self) -> Option<&Path> {
        self.document_dir.as_deref()
    }
    /// Returns the path to the user's download directory.
    ///
    /// |Platform | Value                  | Example                  |
    /// | ------- | ---------------------- | ------------------------ |
    /// | Linux   | `XDG_DOWNLOAD_DIR`     | /home/yourdevice/Downloads    |
    /// | macOS   | `$HOME`/Downloads      | /Users/YourDevice/Downloads   |
    /// | Windows | `{FOLDERID_Downloads}` | C:\Users\YourDevice\Downloads |
    pub fn download_dir(&self) -> Option<&Path> {
        self.download_dir.as_deref()
    }
    /// Returns the path to the user's font directory.
    ///
    /// |Platform | Value                                                | Example                        |
    /// | ------- | ---------------------------------------------------- | ------------------------------ |
    /// | Linux   | `$XDG_DATA_HOME`/fonts or `$HOME`/.local/share/fonts | /home/yourdevice/.local/share/fonts |
    /// | macOS   | `$HOME`/Library/Fonts                                | /Users/YourDevice/Library/Fonts     |
    /// | Windows | –                                                    | –                              |
    pub fn font_dir(&self) -> Option<&Path> {
        self.font_dir.as_deref()
    }
    /// Returns the path to the user's picture directory.
    ///
    /// |Platform | Value                 | Example                 |
    /// | ------- | --------------------- | ----------------------- |
    /// | Linux   | `XDG_PICTURES_DIR`    | /home/yourdevice/Pictures    |
    /// | macOS   | `$HOME`/Pictures      | /Users/YourDevice/Pictures   |
    /// | Windows | `{FOLDERID_Pictures}` | C:\Users\YourDevice\Pictures |
    pub fn picture_dir(&self) -> Option<&Path> {
        self.picture_dir.as_deref()
    }
    /// Returns the path to the user's public directory.
    ///
    /// |Platform | Value                 | Example             |
    /// | ------- | --------------------- | ------------------- |
    /// | Linux   | `XDG_PUBLICSHARE_DIR` | /home/yourdevice/Public  |
    /// | macOS   | `$HOME`/Public        | /Users/YourDevice/Public |
    /// | Windows | `{FOLDERID_Public}`   | C:\Users\Public     |
    pub fn public_dir(&self) -> Option<&Path> {
        self.public_dir.as_deref()
    }
    /// Returns the path to the user's template directory.
    ///
    /// |Platform | Value                  | Example                                                    |
    /// | ------- | ---------------------- | ---------------------------------------------------------- |
    /// | Linux   | `XDG_TEMPLATES_DIR`    | /home/yourdevice/Templates                                      |
    /// | macOS   | –                      | –                                                          |
    /// | Windows | `{FOLDERID_Templates}` | C:\Users\YourDevice\AppData\Roaming\Microsoft\Windows\Templates |
    pub fn template_dir(&self) -> Option<&Path> {
        self.template_dir.as_deref()
    }
    /// Returns the path to the user's video directory.
    ///
    /// |Platform | Value               | Example               |
    /// | ------- | ------------------- | --------------------- |
    /// | Linux   | `XDG_VIDEOS_DIR`    | /home/yourdevice/Videos    |
    /// | macOS   | `$HOME`/Movies      | /Users/YourDevice/Movies   |
    /// | Windows | `{FOLDERID_Videos}` | C:\Users\YourDevice\Videos |
    pub fn video_dir(&self) -> Option<&Path> {
        self.video_dir.as_deref()
    }
}

impl ProjectDirs {
    /// Creates a `ProjectDirs` struct directly from a `PathBuf` value.
    /// The argument is used verbatim and is not adapted to operating system standards.
    ///
    /// The use of `ProjectDirs::from_path` is strongly discouraged, as its results will
    /// not follow operating system standards on at least two of three platforms.
    ///
    /// Use [`ProjectDirs::from`] instead.
    pub fn from_path(project_path: PathBuf) -> Option<ProjectDirs> {
        sys::project_dirs_from_path(project_path)
    }
    /// Creates a `ProjectDirs` struct from values describing the project.
    ///
    /// The returned value depends on the operating system and is either
    /// - `Some`, containing project directory paths based on the state of the system's paths at the time `new()` was invoked, or
    /// - `None`, if no valid home directory path could be retrieved from the operating system.
    ///
    /// To determine whether a system provides a valid `$HOME` path, please refer to [`BaseDirs::new`]
    ///
    /// The use of `ProjectDirs::from` (instead of `ProjectDirs::from_path`) is strongly encouraged,
    /// as its results will follow operating system standards on Linux, macOS and Windows.
    ///
    /// # Parameters
    ///
    /// - `qualifier`    – The reverse domain name notation of the application, excluding the organization or application name itself.<br/>
    ///   An empty string can be passed if no qualifier should be used (only affects macOS).<br/>
    ///   Example values: `"com.example"`, `"org"`, `"uk.co"`, `"io"`, `""`
    /// - `organization` – The name of the organization that develops this application, or for which the application is developed.<br/>
    ///   An empty string can be passed if no organization should be used (only affects macOS and Windows).<br/>
    ///   Example values: `"Foo Corp"`, `"YourDevice and Bob Inc"`, `""`
    /// - `application`  – The name of the application itself.<br/>
    ///   Example values: `"Bar App"`, `"ExampleProgram"`, `"Unicorn-Programme"`
    ///
    /// [`BaseDirs::home_dir`]: struct.BaseDirs.html#method.home_dir
    pub fn from(qualifier: &str, organization: &str, application: &str) -> Option<ProjectDirs> {
        sys::project_dirs_from(qualifier, organization, application)
    }
    /// Returns the project path fragment used to compute the project's cache/config/data directories.
    /// The value is derived from the `ProjectDirs::from` call and is platform-dependent.
    pub fn project_path(&self) -> &Path {
        self.project_path.as_path()
    }
    /// Returns the path to the project's cache directory.
    ///
    /// |Platform | Value                                                                 | Example                                             |
    /// | ------- | --------------------------------------------------------------------- | --------------------------------------------------- |
    /// | Linux   | `$XDG_CACHE_HOME`/`_project_path_` or `$HOME`/.cache/`_project_path_` | /home/yourdevice/.cache/barapp                           |
    /// | macOS   | `$HOME`/Library/Caches/`_project_path_`                               | /Users/YourDevice/Library/Caches/com.Foo-Corp.Bar-App    |
    /// | Windows | `{FOLDERID_LocalAppData}`\\`_project_path_`\\cache                    | C:\Users\YourDevice\AppData\Local\Foo Corp\Bar App\cache |
    pub fn cache_dir(&self) -> &Path {
        self.cache_dir.as_path()
    }
    /// Returns the path to the project's config directory.
    ///
    /// |Platform | Value                                                                   | Example                                                        |
    /// | ------- | ----------------------------------------------------------------------- | -------------------------------------------------------------- |
    /// | Linux   | `$XDG_CONFIG_HOME`/`_project_path_` or `$HOME`/.config/`_project_path_` | /home/yourdevice/.config/barapp                                     |
    /// | macOS   | `$HOME`/Library/Application Support/`_project_path_`                    | /Users/YourDevice/Library/Application Support/com.Foo-Corp.Bar-App  |
    /// | Windows | `{FOLDERID_RoamingAppData}`\\`_project_path_`\\config                   | C:\Users\YourDevice\AppData\Roaming\Foo Corp\Bar App\config         |
    pub fn config_dir(&self) -> &Path {
        self.config_dir.as_path()
    }
    /// Returns the path to the project's local config directory.
    ///
    /// |Platform | Value                                                                   | Example                                                        |
    /// | ------- | ----------------------------------------------------------------------- | -------------------------------------------------------------- |
    /// | Linux   | `$XDG_CONFIG_HOME`/`_project_path_` or `$HOME`/.config/`_project_path_` | /home/yourdevice/.config/barapp                                     |
    /// | macOS   | `$HOME`/Library/Application Support/`_project_path_`                    | /Users/YourDevice/Library/Application Support/com.Foo-Corp.Bar-App  |
    /// | Windows | `{FOLDERID_LocalAppData}`\\`_project_path_`\\config                     | C:\Users\YourDevice\AppData\Local\Foo Corp\Bar App\config           |
    pub fn config_local_dir(&self) -> &Path {
        self.config_local_dir.as_path()
    }
    /// Returns the path to the project's data directory.
    ///
    /// |Platform | Value                                                                      | Example                                                       |
    /// | ------- | -------------------------------------------------------------------------- | ------------------------------------------------------------- |
    /// | Linux   | `$XDG_DATA_HOME`/`_project_path_` or `$HOME`/.local/share/`_project_path_` | /home/yourdevice/.local/share/barapp                               |
    /// | macOS   | `$HOME`/Library/Application Support/`_project_path_`                       | /Users/YourDevice/Library/Application Support/com.Foo-Corp.Bar-App |
    /// | Windows | `{FOLDERID_RoamingAppData}`\\`_project_path_`\\data                        | C:\Users\YourDevice\AppData\Roaming\Foo Corp\Bar App\data          |
    pub fn data_dir(&self) -> &Path {
        self.data_dir.as_path()
    }
    /// Returns the path to the project's local data directory.
    ///
    /// |Platform | Value                                                                      | Example                                                       |
    /// | ------- | -------------------------------------------------------------------------- | ------------------------------------------------------------- |
    /// | Linux   | `$XDG_DATA_HOME`/`_project_path_` or `$HOME`/.local/share/`_project_path_` | /home/yourdevice/.local/share/barapp                               |
    /// | macOS   | `$HOME`/Library/Application Support/`_project_path_`                       | /Users/YourDevice/Library/Application Support/com.Foo-Corp.Bar-App |
    /// | Windows | `{FOLDERID_LocalAppData}`\\`_project_path_`\\data                          | C:\Users\YourDevice\AppData\Local\Foo Corp\Bar App\data            |
    pub fn data_local_dir(&self) -> &Path {
        self.data_local_dir.as_path()
    }
    /// Returns the path to the project's preference directory.
    ///
    /// |Platform | Value                                                                   | Example                                                |
    /// | ------- | ----------------------------------------------------------------------- | ------------------------------------------------------ |
    /// | Linux   | `$XDG_CONFIG_HOME`/`_project_path_` or `$HOME`/.config/`_project_path_` | /home/yourdevice/.config/barapp                             |
    /// | macOS   | `$HOME`/Library/Preferences/`_project_path_`                            | /Users/YourDevice/Library/Preferences/com.Foo-Corp.Bar-App  |
    /// | Windows | `{FOLDERID_RoamingAppData}`\\`_project_path_`\\config                   | C:\Users\YourDevice\AppData\Roaming\Foo Corp\Bar App\config |
    pub fn preference_dir(&self) -> &Path {
        self.preference_dir.as_path()
    }
    /// Returns the path to the project's runtime directory.
    ///
    /// The runtime directory contains transient, non-essential data (like sockets or named pipes) that
    /// is expected to be cleared when the user's session ends.
    ///
    /// |Platform | Value                               | Example               |
    /// | ------- | ----------------------------------- | --------------------- |
    /// | Linux   | `$XDG_RUNTIME_DIR`/`_project_path_` | /run/user/1001/barapp |
    /// | macOS   | –                                   | –                     |
    /// | Windows | –                                   | –                     |
    pub fn runtime_dir(&self) -> Option<&Path> {
        self.runtime_dir.as_deref()
    }
    /// Returns the path to the project's state directory.
    ///
    /// The state directory contains data that should be retained between sessions (unlike the runtime
    /// directory), but may not be important/portable enough to be synchronized across machines (unlike
    /// the config/preferences/data directories).
    ///
    /// The returned value depends on the operating system and is either a `Some`, containing a value from the following table, or a `None`.
    ///
    /// |Platform | Value                                                                       | Example                         |
    /// | ------- | --------------------------------------------------------------------------- | ------------------------------- |
    /// | Linux   | `$XDG_STATE_HOME`/`_project_path_` or `$HOME`/.local/state/`_project_path_` | /home/yourdevice/.local/state/barapp |
    /// | macOS   | –                                                                           | –                               |
    /// | Windows | –                                                                           | –                               |
    pub fn state_dir(&self) -> Option<&Path> {
        self.state_dir.as_deref()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_base_dirs() {
        println!("BaseDirs::new())\n{:?}", crate::BaseDirs::new());
    }

    #[test]
    fn test_user_dirs() {
        println!("UserDirs::new())\n{:?}", crate::UserDirs::new());
    }

    #[test]
    fn test_project_dirs() {
        let proj_dirs = crate::ProjectDirs::from("qux", "FooCorp", "BarApp");
        println!(
            "ProjectDirs::from(\"qux\", \"FooCorp\", \"BarApp\")\n{:?}",
            proj_dirs
        );
        let proj_dirs = crate::ProjectDirs::from("qux.zoo", "Foo Corp", "Bar-App");
        println!(
            "ProjectDirs::from(\"qux.zoo\", \"Foo Corp\", \"Bar-App\")\n{:?}",
            proj_dirs
        );
        let proj_dirs = crate::ProjectDirs::from("com", "Foo Corp.", "Bar App");
        println!(
            "ProjectDirs::from(\"com\", \"Foo Corp.\", \"Bar App\")\n{:?}",
            proj_dirs
        );
    }
}
