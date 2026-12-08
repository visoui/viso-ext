//! The check, the download and the install, each answering a future the
//! UI's tasks await: the network on the transport's thread, the hashing
//! and the install on a thread of their own.

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};

use ed25519_dalek::VerifyingKey;
use viso_net::Client;

use crate::feed::{self, Feed};
use crate::install::{self, Kind};

/// Why there is no update, or it could not be had.
#[derive(Debug)]
#[non_exhaustive]
pub enum UpdateError {
    /// The public key is no Ed25519 key in Base64.
    InvalidKey,
    /// The feed is not one: not JSON, not a `viso-update` feed, a field
    /// missing, as it says.
    Feed(String),
    /// The feed's entry for this app is not signed with the app's key.
    BadSignature,
    /// What came down is not what the feed signed: its size or SHA-256
    /// differs.
    Corrupt,
    /// The feed or the package could not be fetched.
    Network(viso_net::Error),
    /// The app is not where an update can replace it: run outside its
    /// bundle, from a build directory or an MSIX installation, as it says.
    NotInstalled(String),
    /// The folder the app is in is not the user's to write.
    NotWritable(PathBuf),
    /// Unpacking or replacing failed, as it says.
    Install(String),
    /// Apps here are updated by their store: a phone, the web.
    Unsupported,
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateError::InvalidKey => f.write_str("the update key is not an Ed25519 public key"),
            UpdateError::Feed(why) => write!(f, "the update feed is not one: {why}"),
            UpdateError::BadSignature => f.write_str("the update is not signed with the app's key"),
            UpdateError::Corrupt => f.write_str("the update downloaded is not the one signed"),
            UpdateError::Network(error) => write!(f, "{error}"),
            UpdateError::NotInstalled(why) => write!(f, "the app cannot be updated: {why}"),
            UpdateError::NotWritable(dir) => {
                write!(f, "{} is not the user's to write", dir.display())
            }
            UpdateError::Install(why) => write!(f, "the update could not be installed: {why}"),
            UpdateError::Unsupported => f.write_str("apps here are updated by their store"),
        }
    }
}

impl std::error::Error for UpdateError {}

impl From<viso_net::Error> for UpdateError {
    fn from(error: viso_net::Error) -> UpdateError {
        UpdateError::Network(error)
    }
}

/// Runs `work` on a thread of its own, its answer awaited.
fn on_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, UpdateError> + Send + 'static,
) -> impl Future<Output = Result<T, UpdateError>> {
    let (done, answer) = viso_common::reply();
    let started = std::thread::Builder::new()
        .name("viso-updater".into())
        .spawn(move || done.complete(Ok(work())));
    async move {
        started.map_err(|e| UpdateError::Install(e.to_string()))?;
        answer
            .await
            .map_err(|e| UpdateError::Install(e.to_string()))?
    }
}

/// The app's updates: its feed, the key what it installs is signed with,
/// and the version it is.
///
/// ```ignore
/// let Some(updater) = viso_updater::Updater::from_build() else { return };
/// if let Some(update) = updater.check().await? {
///     show(update.version(), update.notes());
///     let downloaded = update.download().await?;
///     downloaded.install().await?.restart();
/// }
/// ```
#[derive(Clone)]
pub struct Updater {
    feed: String,
    key: VerifyingKey,
    version: String,
    target: String,
    client: Client,
}

impl fmt::Debug for Updater {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Updater")
            .field("feed", &self.feed)
            .field("version", &self.version)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl Updater {
    /// The updater `[package.update]` in `Viso.toml` describes, with the
    /// version `package.version` gives: `None` when the project names no
    /// feed, or the app was not built by `viso`.
    pub fn from_build() -> Option<Updater> {
        Updater::new(
            option_env!("VISO_UPDATE_FEED")?,
            option_env!("VISO_UPDATE_PUBLIC_KEY")?,
            option_env!("VISO_APP_VERSION")?,
        )
        .ok()
    }

    /// The updater of `version` checking `feed`, installing only what
    /// verifies against `public_key`, an Ed25519 key in Base64. Sweeps
    /// away what the last update left beside the program.
    pub fn new(feed: &str, public_key: &str, version: &str) -> Result<Updater, UpdateError> {
        let key = feed::public_key(public_key).ok_or(UpdateError::InvalidKey)?;
        if let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_owned))
        {
            install::sweep(&dir);
        }
        Ok(Updater {
            feed: feed.to_owned(),
            key,
            version: version.to_owned(),
            target: feed::target(),
            client: Client::builder().build(),
        })
    }

    /// This, fetching through `client`: its proxy, headers and
    /// interceptors, or a [`viso_net::Mock`] in a test.
    pub fn client(mut self, client: Client) -> Updater {
        self.client = client;
        self
    }

    /// This, taking the packages for `target` (`<os>-<arch>`, as `viso
    /// package` names them) rather than this machine's.
    pub fn target(mut self, target: impl Into<String>) -> Updater {
        self.target = target.into();
        self
    }

    /// The version the app is.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Whether an app here updates itself: macOS, Windows, Linux and the
    /// BSDs. A phone's and the web's are updated by their store.
    pub fn is_supported() -> bool {
        cfg!(any(
            target_os = "macos",
            windows,
            all(
                unix,
                not(target_vendor = "apple"),
                not(target_os = "android")
            )
        ))
    }

    /// The update the feed offers: `None` when it offers no newer version,
    /// or none for this machine. Its entry is checked against the key
    /// before it is answered.
    pub async fn check(&self) -> Result<Option<Update>, UpdateError> {
        if !Updater::is_supported() {
            return Err(UpdateError::Unsupported);
        }
        let text = self.client.get(&self.feed).send().await?.text().await?;
        let feed = Feed::parse(&text)?;
        if !feed::is_newer(&feed.version, &self.version) {
            return Ok(None);
        }
        let Some(entry) = feed.entries.into_iter().find(|e| e.target == self.target) else {
            return Ok(None);
        };
        if !entry.verifies(&feed.version, &self.key) {
            return Err(UpdateError::BadSignature);
        }
        let url = feed::resolve(&self.feed, &entry.url);
        let Some(kind) = Kind::of(&url) else {
            return Err(UpdateError::Feed(format!(
                "`{}` is no package an app installs",
                entry.url
            )));
        };
        Ok(Some(Update {
            version: feed.version,
            notes: feed.notes,
            url,
            size: entry.size,
            sha256: entry.sha256,
            kind,
            client: self.client.clone(),
        }))
    }
}

/// A newer version the feed offers, verified as signed.
#[derive(Clone)]
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
pub struct Update {
    version: String,
    notes: String,
    url: String,
    size: u64,
    sha256: String,
    kind: Kind,
    client: Client,
}

impl fmt::Debug for Update {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Update")
            .field("version", &self.version)
            .field("url", &self.url)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl Update {
    /// The version offered.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Its release notes, as the feed has them.
    pub fn notes(&self) -> &str {
        &self.notes
    }

    /// How many bytes its package is.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Downloads the package and checks it is the one the feed signed.
    pub async fn download(&self) -> Result<Downloaded, UpdateError> {
        self.download_with(|_, _| {}).await
    }

    /// As [`Update::download`], calling `progress` with the bytes received
    /// so far and how many there are, on the transport's thread.
    pub async fn download_with(
        &self,
        progress: impl Fn(u64, u64) + Send + Sync + 'static,
    ) -> Result<Downloaded, UpdateError> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            let _ = progress;
            Err(UpdateError::Unsupported)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            use sha2::{Digest, Sha256};
            use std::sync::atomic::{AtomicU32, Ordering};

            static NEXT: AtomicU32 = AtomicU32::new(0);
            let name = self
                .url
                .split(['?', '#'])
                .next()
                .and_then(|u| u.rsplit('/').next())
                .filter(|n| !n.is_empty())
                .unwrap_or("update");
            let dir = std::env::temp_dir().join(format!(
                "viso-update-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).map_err(|e| UpdateError::Install(e.to_string()))?;
            let file = dir.join(name);
            let size = self.size;
            let response = self
                .client
                .get(&self.url)
                .on_receive(move |got, _| progress(got, size))
                .send()
                .await?;
            if let Err(error) = response.save(&file).await {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(error.into());
            }
            let (expected, checked) = (self.sha256.clone(), file.clone());
            let whole = on_thread(move || {
                let bytes =
                    std::fs::read(&checked).map_err(|e| UpdateError::Install(e.to_string()))?;
                let hash: String = Sha256::digest(&bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                Ok(bytes.len() as u64 == size && hash.eq_ignore_ascii_case(&expected))
            })
            .await;
            match whole {
                Ok(true) => Ok(Downloaded {
                    dir,
                    file,
                    kind: self.kind,
                    version: self.version.clone(),
                }),
                Ok(false) => {
                    let _ = std::fs::remove_dir_all(&dir);
                    Err(UpdateError::Corrupt)
                }
                Err(error) => {
                    let _ = std::fs::remove_dir_all(&dir);
                    Err(error)
                }
            }
        }
    }
}

/// A package downloaded and checked, until it is installed; dropped, it
/// is deleted.
#[derive(Debug)]
pub struct Downloaded {
    dir: PathBuf,
    file: PathBuf,
    kind: Kind,
    version: String,
}

impl Drop for Downloaded {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Downloaded {
    /// Where it is.
    pub fn path(&self) -> &Path {
        &self.file
    }

    /// The version it is.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Puts it in the place of the running app: its `.app` on macOS, the
    /// files beside its program on Windows and Linux. The app runs on as
    /// it was until it is started again.
    pub async fn install(self) -> Result<Installed, UpdateError> {
        let at = install::running_app(self.kind)?;
        self.install_at(at).await
    }

    /// Puts it in the place of the app at `at`: a `.app` for a macOS disk
    /// image, the program's folder for an archive.
    pub async fn install_at(self, at: impl Into<PathBuf>) -> Result<Installed, UpdateError> {
        let at = at.into();
        let program = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| at.join(n)))
            .unwrap_or_else(|| at.clone());
        let kind = self.kind;
        let target = at.clone();
        on_thread(move || {
            install::install(kind, &self.file, &target)?;
            drop(self);
            Ok(())
        })
        .await?;
        Ok(Installed { kind, at, program })
    }
}

/// An update in the place of the app, which runs the new version once it
/// is started again.
#[derive(Debug)]
pub struct Installed {
    kind: Kind,
    at: PathBuf,
    program: PathBuf,
}

impl Installed {
    /// Where the app it replaced is.
    pub fn path(&self) -> &Path {
        &self.at
    }

    /// Starts the new version, beside this one: the app quits after.
    pub fn relaunch(&self) -> std::io::Result<()> {
        install::relaunch(self.kind, &self.at, &self.program)
    }

    /// Starts the new version and ends this process.
    pub fn restart(self) -> ! {
        let _ = self.relaunch();
        std::process::exit(0)
    }
}
