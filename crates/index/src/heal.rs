//! One more download for a model whose weights turn out damaged only when a
//! graphics card fails.
//!
//! A card has its own file of the model, so a load there never opens the
//! weights that candle reads. Damaged ones show when the model moves to the
//! CPU, after the load and its own self-heal are long done.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crystalline_core::config;
use hf_hub::HFClient;

use crate::embed::hub_dir_name;
use crate::embed::models::{PinnedRepo, remove_failed_snapshot, sha256_file};
use crate::error::Result;
use crate::hub::{HubFiles, HubLimits, HubRepo, ensure_files_with};

/// What a later build needs to download the pinned snapshot again. Only for a
/// slot that was loaded from that snapshot: an older one is never removed.
pub(crate) struct Heal {
    client: HFClient,
    cache_dir: PathBuf,
    runtime: tokio::runtime::Handle,
    /// One download for each load of the model.
    done: AtomicBool,
}

impl Heal {
    pub(crate) fn new(client: &HFClient, cache_dir: &Path) -> Heal {
        Heal {
            client: client.clone(),
            cache_dir: cache_dir.to_path_buf(),
            runtime: tokio::runtime::Handle::current(),
            done: AtomicBool::new(false),
        }
    }

    /// The load itself downloaded the files again, so nobody does it later.
    pub(crate) fn used(&self) {
        self.done.store(true, Ordering::SeqCst);
    }
}

/// Whether the weights are what the Hub sent: the cache names the content of
/// a large file by its SHA-256. `false` when that cannot be told.
fn weights_are_intact(files: &HubFiles, cache_dir: &Path, repo: &str) -> bool {
    let blobs = cache_dir.join(hub_dir_name(repo)).join("blobs");
    let digest = files.weights().ok().and_then(|path| sha256_file(path));
    digest.is_some_and(|name| blobs.join(name).is_file())
}

/// `build` with `files`. When it fails, the pinned snapshot is removed and
/// fetched again once, and `build` gets the new files. Weights that are as
/// the Hub sent them stay: the build then failed for another reason, such as
/// too little memory. Runs on a blocking thread.
pub(crate) fn build_or_heal<T>(
    files: &HubFiles,
    pinned: &PinnedRepo<'_>,
    hub: &HubRepo<'static>,
    heal: Option<&Heal>,
    build: impl Fn(&HubFiles) -> Result<T>,
) -> Result<T> {
    let first = match build(files) {
        Ok(model) => return Ok(model),
        Err(error) => error,
    };
    let Some(heal) = heal else {
        return Err(first);
    };
    if weights_are_intact(files, &heal.cache_dir, pinned.repo)
        || heal.done.swap(true, Ordering::SeqCst)
    {
        return Err(first);
    }
    tracing::warn!(
        model = pinned.id,
        error = %first,
        "the {} failed to load on the CPU; downloading it again once",
        pinned.what
    );
    let user_dir = config::models_dir_is_user_provided();
    remove_failed_snapshot(&heal.cache_dir, pinned, user_dir);
    let limits = HubLimits::default();
    let fetch = ensure_files_with(&heal.client, &heal.cache_dir, hub, true, &limits);
    build(&heal.runtime.block_on(fetch)?)
}
