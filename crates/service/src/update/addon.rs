//! The download of the GPU add-on from a release: the one of the running
//! version for `gpu install`, and the new one for `update now`, which first
//! asks what is installed ([`InstalledAddon`]).
//!
//! The zip goes through the same checks as every other release asset. What it
//! holds is checked once more against the table in the binary when it is
//! installed (`crystalline_core::addon`).

use std::path::Path;

use crystalline_core::addon::{self, AddonState, addon_asset_name};
use crystalline_core::update::{LatestRelease, Sha256Digest, verify_digest};

use super::client::UpdateError;
use super::now::{ReleaseSource, Verified, download_dir, fetch_verified_from, take_lock};

/// Download the add-on of `release` into the release's download folder under
/// the cache folder `cache_dir` and verify it, holding the update lock. The
/// caller installs from [`Verified::bytes`]; the file is only what the
/// download leaves behind.
pub async fn fetch_addon(
    source: &ReleaseSource,
    release: &LatestRelease,
    cache_dir: &Path,
) -> Result<Verified, UpdateError> {
    let _lock = take_lock(cache_dir)?;
    fetch_addon_locked(source, release, cache_dir).await
}

/// [`fetch_addon`] for a caller that holds the update lock already, as
/// `update now` does.
pub async fn fetch_addon_locked(
    source: &ReleaseSource,
    release: &LatestRelease,
    cache_dir: &Path,
) -> Result<Verified, UpdateError> {
    let asset = addon_asset_name(&release.version.render());
    let dir = download_dir(cache_dir, &release.tag);
    fetch_verified_from(source, release, &asset, &dir)
        .await
        .map_err(|err| match err {
            UpdateError::NoDigest => UpdateError::NoAddon,
            // The API did not say what the release holds, so only this does.
            UpdateError::Status(404) if !release.from_api => UpdateError::NoAddon,
            err => err,
        })
}

/// The add-on that is on this machine when an update starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledAddon {
    /// Every file of it has the content this build asks for.
    pub ready: bool,
    /// The sha256 of the zip it came from, when that is known.
    pub from: Option<Sha256Digest>,
}

impl InstalledAddon {
    /// Reads and checks every file, about 53 MB; `None` when no add-on is
    /// installed. One for another version or a damaged one is there, and not
    /// ready.
    pub fn read(state_dir: &Path) -> Option<InstalledAddon> {
        let ready = match addon::inspect(state_dir) {
            AddonState::Absent => return None,
            AddonState::Ready { .. } => true,
            AddonState::OtherVersion { .. } | AddonState::Damaged { .. } => false,
        };
        Some(InstalledAddon {
            ready,
            from: addon::installed_from(state_dir),
        })
    }

    /// Whether the add-on of `release` is the very zip that is installed.
    /// The name of its version does not count, only the bytes. `false` also
    /// when GitHub's API did not say what the release holds. The same files
    /// can come in a zip with other bytes, which only a download shows
    /// ([`addon::note_same_files`]).
    pub fn is_of(&self, release: &LatestRelease) -> bool {
        let listed = release
            .digests
            .get(&addon_asset_name(&release.version.render()));
        match (&self.from, listed) {
            (Some(from), Some(listed)) => self.ready && verify_digest(from, listed).is_ok(),
            _ => false,
        }
    }
}
