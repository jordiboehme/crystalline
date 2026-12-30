//! The download of the GPU add-on from the release of the running version.
//!
//! The zip goes through the same checks as every other release asset. What it
//! holds is checked once more against the table in the binary when it is
//! installed (`crystalline_core::addon`).

use std::path::Path;

use crystalline_core::addon::addon_asset_name;
use crystalline_core::update::LatestRelease;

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
    let asset = addon_asset_name(&release.version.render());
    let _lock = take_lock(cache_dir)?;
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
