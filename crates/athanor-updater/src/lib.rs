//! Signed updates from GitHub releases.
//!
//! Every release carries `latest.json`, which names the version and each package with its size
//! and SHA-256, and `latest.json.sig`, an Ed25519 signature over that file's exact bytes. The
//! public half of the key is compiled in from `packaging/update-key.pub`. An update is taken only
//! when the signature verifies, the version is newer than the running one, and the package
//! matches the size and hash in the manifest. A build without a key does not update at all.
//!
//! [`Updater::check`] and [`Updater::download`] touch only the network and a temporary folder;
//! nothing is installed before [`Updater::install`]. All of them block.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;
use sha2::{Digest as _, Sha256};

mod http;
mod install;
mod manifest;
mod signing;
mod version;

pub use install::{Applied, InstallKind, asset_name, detect_install};
pub use manifest::{Manifest, ManifestAsset};
pub use signing::{KeyError, PublicKey, SecretKey};
pub use version::is_newer;

/// The public update key, as base64 text. Empty until one is made, which turns updates off.
pub const EMBEDDED_PUBLIC_KEY: &str = include_str!("../../../packaging/update-key.pub");

/// The repository releases come from.
pub const REPO: &str = "khaodius/athanor";

const MANIFEST_NAME: &str = "latest.json";
const SIGNATURE_NAME: &str = "latest.json.sig";
/// Manifests, signatures and release listings are small; anything larger is not one.
const SMALL_LIMIT: usize = 1024 * 1024;
const TEMP_PREFIX: &str = "athanor-update-";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// This build cannot update, and why.
    #[error("{0}")]
    Disabled(&'static str),
    #[error("GitHub could not be reached: {0}")]
    Network(String),
    #[error("GitHub answered {0}")]
    Status(u32),
    #[error(
        "No release can be seen. If the repository is private, turn on the GitHub CLI sign-in."
    )]
    NoRelease,
    #[error("The GitHub CLI gave no sign-in ({0}). Run `gh auth login` first.")]
    SignIn(String),
    #[error("The update is not signed with Athanor's key: {0}")]
    Signature(String),
    #[error("The update's manifest is not usable: {0}")]
    Manifest(String),
    #[error("Version {0} is out. This copy was built from source: pull and build it again.")]
    Source(String),
    #[error("The release has no {0}")]
    NoAsset(String),
    #[error("{name} is {actual} bytes, but the release lists {expected}")]
    SizeMismatch { name: String, expected: u64, actual: u64 },
    #[error("{0} does not match the hash the release lists")]
    HashMismatch(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("The update was not installed: {0}")]
    Install(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// A newer release, with the package that fits this copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub version: String,
    pub notes_url: String,
    pub asset: ManifestAsset,
    pub install: InstallKind,
}

/// A package that was downloaded and matched its hash.
#[derive(Debug)]
pub struct Downloaded {
    pub version: String,
    install: InstallKind,
    asset: ManifestAsset,
    path: PathBuf,
    dir: PathBuf,
}

/// The release as GitHub's API lists it, for a private repository.
#[derive(Deserialize)]
struct Listing {
    assets: Vec<ListedAsset>,
}

#[derive(Deserialize)]
struct ListedAsset {
    name: String,
    url: String,
}

/// Where one release's files are read from.
enum Source {
    /// A folder address: GitHub's public downloads, or a test server.
    Folder(String),
    /// GitHub's API, with the sign-in that can see the repository.
    Api { token: String, listing: Listing },
}

#[derive(Debug)]
pub struct Updater {
    current: &'static str,
    key: std::result::Result<PublicKey, &'static str>,
}

impl Updater {
    /// `current` is the running version.
    pub fn new(current: &'static str) -> Self {
        Self::with_key(current, EMBEDDED_PUBLIC_KEY)
    }

    fn with_key(current: &'static str, key: &str) -> Self {
        let key = if key.trim().is_empty() {
            Err(
                "This build has no update key, so it cannot tell a genuine update. Updates are off.",
            )
        } else {
            PublicKey::parse(key)
                .map_err(|_| "This build's update key is damaged. Updates are off.")
        };
        Self { current, key }
    }

    /// Why this build does not update, when it does not.
    pub fn disabled_reason(&self) -> Option<&'static str> {
        self.key.as_ref().err().copied()
    }

    fn key(&self) -> Result<&PublicKey> {
        self.key.as_ref().map_err(|why| Error::Disabled(why))
    }

    fn agent(&self) -> String {
        format!("athanor/{}", self.current)
    }

    /// A small file in full, or `None` when there is none.
    fn small(&self, url: &str, accept: &str, token: Option<&str>) -> Result<Option<Vec<u8>>> {
        let mut out = Vec::new();
        let status = http::get(&self.agent(), url, accept, token, &mut |chunk| {
            if out.len() + chunk.len() > SMALL_LIMIT {
                return Err(Error::Manifest("it is too large".into()));
            }
            out.extend_from_slice(chunk);
            Ok(())
        })?;
        match status {
            200 => Ok(Some(out)),
            404 => Ok(None),
            s => Err(Error::Status(s)),
        }
    }

    /// Finds the latest release. `github_cli` reads it with the GitHub CLI's sign-in, which a
    /// private repository needs.
    fn source(&self, github_cli: bool) -> Result<Source> {
        // A test server. What it serves still has to be signed with the key in this build.
        if let Ok(base) = std::env::var("ATHANOR_UPDATE_URL") {
            return Ok(Source::Folder(base.trim_end_matches('/').to_owned()));
        }
        if !github_cli {
            return Ok(Source::Folder(format!(
                "https://github.com/{REPO}/releases/latest/download"
            )));
        }
        let token = github_token()?;
        let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
        let listing = self
            .small(&url, "application/vnd.github+json", Some(&token))?
            .ok_or(Error::NoRelease)?;
        let listing = serde_json::from_slice(&listing)
            .map_err(|e| Error::Manifest(format!("GitHub's listing: {e}")))?;
        Ok(Source::Api { token, listing })
    }

    /// The address of a release's file, and the sign-in to read it with.
    fn locate<'a>(
        source: &'a Source,
        name: &str,
        public: Option<&str>,
    ) -> Option<(String, Option<&'a str>)> {
        match source {
            Source::Folder(base) => {
                let test = base.starts_with("http://");
                let url = match public {
                    Some(u) if !test => u.to_owned(),
                    _ => format!("{base}/{name}"),
                };
                Some((url, None))
            }
            Source::Api { token, listing } => listing
                .assets
                .iter()
                .find(|a| a.name == name && a.url.starts_with("https://api.github.com/"))
                .map(|a| (a.url.clone(), Some(token.as_str()))),
        }
    }

    fn release_file(&self, source: &Source, name: &str) -> Result<Option<Vec<u8>>> {
        match Self::locate(source, name, None) {
            Some((url, token)) => self.small(&url, "application/octet-stream", token),
            None => Ok(None),
        }
    }

    /// The latest release when it is newer than this build, with the package for this copy.
    pub fn check(&self, github_cli: bool) -> Result<Option<Update>> {
        let key = self.key()?;
        let source = self.source(github_cli)?;
        let manifest = self.release_file(&source, MANIFEST_NAME)?.ok_or(Error::NoRelease)?;
        let signature = self
            .release_file(&source, SIGNATURE_NAME)?
            .ok_or_else(|| Error::Signature("the release has no signature".into()))?;
        self.accept(key, &manifest, &signature, detect_install())
    }

    /// Verifies a manifest and picks from it. Nothing in it is read before its signature holds.
    fn accept(
        &self,
        key: &PublicKey,
        manifest: &[u8],
        signature: &[u8],
        install: InstallKind,
    ) -> Result<Option<Update>> {
        let signature = std::str::from_utf8(signature)
            .map_err(|_| Error::Signature("the signature is not text".into()))?;
        key.verify(manifest, signature)?;
        let manifest = Manifest::parse(manifest)?;
        if !is_newer(&manifest.version, self.current) {
            return Ok(None);
        }
        let name = asset_name(install, &manifest.version)
            .ok_or_else(|| Error::Source(manifest.version.clone()))?;
        let asset = manifest.asset(&name).cloned().ok_or(Error::NoAsset(name))?;
        Ok(Some(Update {
            version: manifest.version,
            notes_url: manifest.notes_url,
            asset,
            install,
        }))
    }

    /// Downloads the package, counting the bytes into `done`, and compares it with the manifest.
    /// Nothing is kept when it does not match.
    pub fn download(
        &self,
        update: &Update,
        github_cli: bool,
        done: &AtomicU64,
    ) -> Result<Downloaded> {
        self.key()?;
        let source = self.source(github_cli)?;
        let asset = &update.asset;
        let (url, token) = Self::locate(&source, &asset.name, Some(&asset.url))
            .ok_or_else(|| Error::NoAsset(asset.name.clone()))?;
        // Named for this process, so two copies of Athanor do not write to one file.
        let dir = std::env::temp_dir().join(format!(
            "{TEMP_PREFIX}{}-{}",
            update.version,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(&asset.name);
        let fetch = || -> Result<()> {
            let mut file = std::fs::File::create(&path)?;
            let mut hasher = Sha256::new();
            let mut size = 0u64;
            let status =
                http::get(&self.agent(), &url, "application/octet-stream", token, &mut |chunk| {
                    size += chunk.len() as u64;
                    if size > asset.size {
                        return Err(Error::SizeMismatch {
                            name: asset.name.clone(),
                            expected: asset.size,
                            actual: size,
                        });
                    }
                    hasher.update(chunk);
                    file.write_all(chunk)?;
                    done.store(size, Ordering::Relaxed);
                    Ok(())
                })?;
            if status != 200 {
                return Err(Error::Status(status));
            }
            manifest::check_download(asset, size, &hex(&hasher.finalize()))
        };
        if let Err(e) = fetch() {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
        Ok(Downloaded {
            version: update.version.clone(),
            install: update.install,
            asset: update.asset.clone(),
            path,
            dir,
        })
    }

    /// Installs the package. With `relaunch` the new version starts once this process has quit;
    /// see [`Applied`] for who starts it.
    pub fn install(&self, downloaded: &Downloaded, relaunch: bool) -> Result<Applied> {
        // It may have lain in the temporary folder for hours.
        let bytes = std::fs::read(&downloaded.path)?;
        manifest::check_download(
            &downloaded.asset,
            bytes.len() as u64,
            &hex(&Sha256::digest(&bytes)),
        )?;
        drop(bytes);
        install::apply(downloaded, relaunch)
    }

    /// Removes what earlier updates left behind. Call it once at start, off the main thread.
    pub fn clean_up(&self) {
        install::clean_up();
    }
}

/// The GitHub CLI's sign-in, or `ATHANOR_GITHUB_TOKEN`. It is sent to `api.github.com` only, and
/// never written anywhere.
fn github_token() -> Result<String> {
    if let Ok(t) = std::env::var("ATHANOR_GITHUB_TOKEN")
        && !t.trim().is_empty()
    {
        return Ok(t.trim().to_owned());
    }
    let mut cmd = std::process::Command::new("gh");
    cmd.args(["auth", "token", "--hostname", "github.com"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|_| Error::SignIn("it is not installed".into()))?;
    let token = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || token.is_empty() || token.contains(char::is_whitespace) {
        return Err(Error::SignIn("nobody is signed in".into()));
    }
    Ok(token)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(version: &str) -> Vec<u8> {
        let assets = [InstallKind::Setup, InstallKind::Portable]
            .map(|k| asset_name(k, version).unwrap())
            .map(|name| ManifestAsset {
                url: format!("https://github.com/{REPO}/releases/download/v{version}/{name}"),
                name,
                sha256: "a".repeat(64),
                size: 5,
            })
            .to_vec();
        Manifest {
            version: version.into(),
            pub_date: "2027-01-01T00:00:00Z".into(),
            notes_url: format!("https://github.com/{REPO}/releases/tag/v{version}"),
            assets,
        }
        .to_json()
        .unwrap()
    }

    fn accept(version: &str, signer: u8, install: InstallKind) -> Result<Option<Update>> {
        let ours = SecretKey::from_seed([3; 32]).public_key();
        let updater = Updater::with_key("0.1.0", &ours.to_base64());
        let m = manifest(version);
        let sig = SecretKey::from_seed([signer; 32]).sign(&m);
        updater.accept(&ours, &m, sig.as_bytes(), install)
    }

    #[test]
    fn takes_only_newer_signed_releases() {
        let u = accept("0.1.1", 3, InstallKind::Setup).unwrap().unwrap();
        assert_eq!(u.asset.name, "athanor-0.1.1-x64-setup.exe");
        assert!(accept("0.1.0", 3, InstallKind::Setup).unwrap().is_none());
        assert!(accept("0.1.0-alpha.1", 3, InstallKind::Setup).unwrap().is_none());
        assert!(matches!(accept("0.1.1", 4, InstallKind::Setup), Err(Error::Signature(_))));
        assert!(matches!(accept("0.1.1", 3, InstallKind::Source), Err(Error::Source(_))));
    }

    #[test]
    fn no_key_means_no_updates() {
        for key in ["", "\n", "not a key"] {
            let u = Updater::with_key("0.1.0", key);
            assert!(u.disabled_reason().is_some());
            assert!(matches!(u.check(false), Err(Error::Disabled(_))));
        }
    }

    #[test]
    fn the_embedded_key_parses() {
        if !EMBEDDED_PUBLIC_KEY.trim().is_empty() {
            PublicKey::parse(EMBEDDED_PUBLIC_KEY).unwrap();
        }
    }
}
