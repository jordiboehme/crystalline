//! The file of a model for ONNX Runtime, as `crystalline gpu` sees
//! it: is it there, fetch it, remove it.
//!
//! The loader only looks: it takes the file from beside the model files it
//! loads and never fetches it. So this looks in the same place, and a check
//! that says [`OnnxFileState::Good`] is one the loader agrees with.

use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use super::models::{
    LocalModel, OnnxFile, SnapshotChoice, choose_snapshot, hub_dir_name, sha256_file,
};
use crate::error::{IndexError, Result};
use crate::nli::NliModel;

/// A model that the add-on may have a file for.
#[derive(Debug, Clone, Copy)]
pub enum AddOnModel<'a> {
    /// The embedding model.
    Embedding(&'a LocalModel),
    /// The model of the contradiction check.
    Contradiction(&'a NliModel),
}

impl<'a> From<&'a LocalModel> for AddOnModel<'a> {
    fn from(model: &'a LocalModel) -> Self {
        AddOnModel::Embedding(model)
    }
}

impl<'a> From<&'a NliModel> for AddOnModel<'a> {
    fn from(model: &'a NliModel) -> Self {
        AddOnModel::Contradiction(model)
    }
}

impl AddOnModel<'_> {
    /// The short id of the model.
    pub fn id(self) -> &'static str {
        match self {
            AddOnModel::Embedding(model) => model.id,
            AddOnModel::Contradiction(model) => model.id,
        }
    }

    /// The approximate download of the model's own files, in megabytes.
    pub fn download_mb(self) -> u64 {
        match self {
            AddOnModel::Embedding(model) => model.download_mb,
            AddOnModel::Contradiction(model) => model.download_mb,
        }
    }

    /// Its file for the add-on, when it has one.
    pub fn onnx(self) -> Option<OnnxFile> {
        match self {
            AddOnModel::Embedding(model) => model.onnx,
            AddOnModel::Contradiction(model) => model.onnx,
        }
    }

    fn repo(self) -> &'static str {
        match self {
            AddOnModel::Embedding(model) => model.repo,
            AddOnModel::Contradiction(model) => model.repo,
        }
    }

    fn revision(self) -> &'static str {
        match self {
            AddOnModel::Embedding(model) => model.revision,
            AddOnModel::Contradiction(model) => model.revision,
        }
    }
}

/// What [`check_onnx_file`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnnxFileState {
    /// It is there with the pinned content.
    Good,
    /// It is not there.
    Missing,
    /// It is there with another content.
    WrongContent,
    /// It is there and cannot be read now, so nobody knows its content.
    Unreadable,
    /// The index was made with an older version of the model, which stays in
    /// use, and the file fits only the pinned one.
    OlderModel,
}

/// The file of one model and its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnnxFileCheck {
    /// Where the loader looks for it.
    pub path: PathBuf,
    /// Its state.
    pub state: OnnxFileState,
}

fn snapshot_file(models_dir: &Path, repo: &str, commit: &str, file: &str) -> PathBuf {
    models_dir
        .join(hub_dir_name(repo))
        .join("snapshots")
        .join(commit)
        .join(file)
}

/// The model's file for ONNX Runtime beside the files a load reads, when it is
/// there with the pinned content.
#[cfg(all(
    feature = "local-embeddings",
    any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test)
))]
pub(crate) fn onnx_file<'a>(
    files: &crate::hub::HubFiles,
    model: impl Into<AddOnModel<'a>>,
    onnx: &OnnxFile,
) -> std::result::Result<PathBuf, crate::device::CpuReason> {
    use crate::addon_facts::model_file_problem;
    let model = model.into();
    let missing = || model_file_problem(OnnxFileState::Missing, false);
    let Ok(dir) = files.snapshot_dir() else {
        return Err(missing().unwrap_or(crate::device::CpuReason::NoAddon));
    };
    let path = dir.join(onnx.path);
    let mut state = file_state(&path, onnx);
    // <models>/<repository>/snapshots/<commit>
    if state != OnnxFileState::Good
        && !dir.ends_with(model.revision())
        && let Some(models_dir) = dir.ancestors().nth(3)
        && let SnapshotChoice::Older {
            pinned_differs: true,
            ..
        } = snapshot_in_use(models_dir, model)
    {
        state = OnnxFileState::OlderModel;
    }
    let own_folder = crystalline_core::config::models_dir_is_user_provided();
    model_file_problem(state, own_folder).map_or(Ok(path), Err)
}

/// The snapshot that a load of the model takes.
fn snapshot_in_use(models_dir: &Path, model: AddOnModel<'_>) -> SnapshotChoice {
    match model {
        AddOnModel::Embedding(model) => choose_snapshot(models_dir, model),
        // Its loader takes the pinned commit and never an older one.
        AddOnModel::Contradiction(_) => SnapshotChoice::Missing,
    }
}

/// Looks for the model's file and reads it whole to check its digest, which
/// takes about a second. `None` for a model that has no such file. No network.
pub fn check_onnx_file<'a>(
    models_dir: &Path,
    model: impl Into<AddOnModel<'a>>,
) -> Option<OnnxFileCheck> {
    let model = model.into();
    let onnx = model.onnx()?;
    let (commit, older) = match snapshot_in_use(models_dir, model) {
        SnapshotChoice::Older {
            commit,
            pinned_differs,
        } => (commit, pinned_differs),
        SnapshotChoice::Pinned { .. } | SnapshotChoice::Missing => {
            (model.revision().to_string(), false)
        }
    };
    let path = snapshot_file(models_dir, model.repo(), &commit, onnx.path);
    let state = if older {
        OnnxFileState::OlderModel
    } else {
        file_state(&path, &onnx)
    };
    Some(OnnxFileCheck { path, state })
}

/// The state of the file at `path`, read once.
pub(crate) fn file_state(path: &Path, onnx: &OnnxFile) -> OnnxFileState {
    match std::fs::metadata(path) {
        Ok(found) if found.is_file() => match sha256_file(path) {
            Some(digest) if digest == onnx.sha256 => OnnxFileState::Good,
            Some(_) => OnnxFileState::WrongContent,
            None => OnnxFileState::Unreadable,
        },
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => OnnxFileState::Unreadable,
        _ => OnnxFileState::Missing,
    }
}

/// Where a new file waits until it is checked, beside the models. The name is
/// short, because Windows limits the length of a path.
const NEW_FILES: &str = "onnx-new";

/// The lock of [`lock_onnx_files`]. It stays on the disk, empty.
const NEW_FILES_LOCK: &str = "onnx-new.lock";

/// Held by the one install that changes the files for ONNX Runtime. It goes
/// when this drops or the process ends.
#[derive(Debug)]
pub struct OnnxFilesLock(#[allow(dead_code)] File);

/// Takes the lock for a whole install, without waiting: the other one can
/// download for a long time. Only for Crystalline's own cache.
pub fn lock_onnx_files(models_dir: &Path) -> Result<OnnxFilesLock> {
    let path = models_dir.join(NEW_FILES_LOCK);
    let failed = |err: io::Error| IndexError::Embedding(at(&path, err).to_string());
    std::fs::create_dir_all(models_dir).map_err(failed)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(OnnxFilesLock(file)),
        Err(TryLockError::WouldBlock) => Err(IndexError::Embedding(
            "another crystalline gpu install is running".to_string(),
        )),
        Err(TryLockError::Error(err)) => Err(failed(err)),
    }
}

/// Removes what waits for this model. A file of the other model stays, so one
/// install can bring both.
fn clear_waiting(models_dir: &Path, model: AddOnModel<'_>) -> io::Result<bool> {
    let waiting = models_dir.join(NEW_FILES);
    let removed = remove_file(&waiting.join(hub_dir_name(model.repo())))?;
    // Only when nothing waits any more.
    let _ = std::fs::remove_dir(&waiting);
    Ok(removed)
}

/// Clears what an earlier replacement of this model's file left. A good file
/// among it is put in its place first when there is none, so it is not
/// downloaded again; when that fails, it stays for the next try. No network.
pub fn settle_new_files<'a>(
    _lock: &OnnxFilesLock,
    models_dir: &Path,
    model: impl Into<AddOnModel<'a>>,
) -> Result<()> {
    let model = model.into();
    let failed = |err: io::Error| IndexError::Embedding(err.to_string());
    if let Some(onnx) = &model.onnx() {
        let waiting = models_dir.join(NEW_FILES);
        let new = snapshot_file(&waiting, model.repo(), model.revision(), onnx.path);
        let wanted = check_onnx_file(models_dir, model).is_some_and(|found| {
            matches!(
                found.state,
                OnnxFileState::Missing | OnnxFileState::WrongContent
            )
        });
        if wanted && file_state(&new, onnx) == OnnxFileState::Good {
            put_in_place(&new, models_dir, model, onnx).map_err(failed)?;
        }
    }
    clear_waiting(models_dir, model).map_err(failed)?;
    Ok(())
}

/// Puts a freshly fetched file in the place of one with the wrong content.
/// The hub's cache would take the bad file for the download, so the new one
/// comes into a folder of its own, and the bad one goes only after the new
/// one was checked. Only for Crystalline's own cache.
pub async fn replace_onnx_file(
    _lock: &OnnxFilesLock,
    models_dir: &Path,
    model: impl Into<AddOnModel<'static>>,
) -> Result<()> {
    let model = model.into();
    replace_with(models_dir, model, |folder| async move {
        download_onnx_file(&folder, model).await
    })
    .await
}

async fn replace_with<F: Future<Output = Result<PathBuf>>>(
    models_dir: &Path,
    model: AddOnModel<'_>,
    fetch: impl FnOnce(PathBuf) -> F,
) -> Result<()> {
    let Some(onnx) = &model.onnx() else {
        return Ok(());
    };
    let failed = |err: io::Error| IndexError::Embedding(err.to_string());
    let waiting = models_dir.join(NEW_FILES);
    clear_waiting(models_dir, model).map_err(failed)?;
    let fetched = async {
        let new = fetch(waiting).await?;
        if file_state(&new, onnx) != OnnxFileState::Good {
            return Err(IndexError::Embedding(
                "the downloaded file has the wrong content".to_string(),
            ));
        }
        Ok(new)
    }
    .await;
    // A good file that cannot be put in its place stays for the next try.
    let put = match fetched {
        Ok(new) => {
            put_in_place(&new, models_dir, model, onnx).map_err(failed)?;
            Ok(())
        }
        Err(err) => Err(err),
    };
    let _ = clear_waiting(models_dir, model);
    put
}

/// Moves the checked file `new` over the one in the snapshot, then removes
/// what the cache still holds of the old one.
fn put_in_place(
    new: &Path,
    models_dir: &Path,
    model: AddOnModel<'_>,
    onnx: &OnnxFile,
) -> io::Result<()> {
    // The snapshot can hold a link to the content.
    let new = std::fs::canonicalize(new)?;
    let path = snapshot_file(models_dir, model.repo(), model.revision(), onnx.path);
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    // Replaces a file, and a link itself and not what it leads to.
    std::fs::rename(&new, &path).map_err(|err| at(&path, err))?;
    if let Err(err) = remove_cached(models_dir, model, Some(&path)) {
        tracing::warn!("an old copy of the model file for the GPU add-on stays: {err}");
    }
    Ok(())
}

/// Fetches the model's file into the model cache at the pinned commit, with
/// the usual notice and progress line, and returns where it is. A file that is
/// there already is not fetched again, whatever its content: remove a bad one
/// first. The model's own files are not part of it.
pub async fn download_onnx_file(
    models_dir: &Path,
    model: impl Into<AddOnModel<'static>>,
) -> Result<PathBuf> {
    let model = model.into();
    #[cfg(feature = "local-embeddings")]
    {
        use crate::hub::{HubRepo, ensure_files};
        let onnx: &'static OnnxFile = match model {
            AddOnModel::Embedding(model) => model.onnx.as_ref(),
            AddOnModel::Contradiction(model) => model.onnx.as_ref(),
        }
        .ok_or_else(|| {
            IndexError::Embedding(format!(
                "the model {} has no file for the GPU add-on",
                model.id()
            ))
        })?;
        let repo = HubRepo {
            repo: model.repo(),
            revision: model.revision(),
            files: std::slice::from_ref(&onnx.path),
            download_mb: onnx.download_mb,
            what: match model {
                AddOnModel::Embedding(_) => "GPU file of the embedding model",
                AddOnModel::Contradiction(_) => "GPU file of the contradiction model",
            },
        };
        let files = ensure_files(models_dir, &repo, true).await?;
        files.required(onnx.path).cloned()
    }
    #[cfg(not(feature = "local-embeddings"))]
    {
        let _ = (models_dir, model);
        Err(IndexError::Unsupported(
            "this build has no local embedding support; rebuild with the 'local-embeddings' feature".into(),
        ))
    }
}

/// Everything the cache holds of the model's file for ONNX Runtime: the file
/// in every snapshot, the content behind it, and what a download that broke
/// off left. The model's other files are not in it. No network.
pub fn onnx_files_in_cache<'a>(
    models_dir: &Path,
    model: impl Into<AddOnModel<'a>>,
) -> io::Result<Vec<PathBuf>> {
    let model = model.into();
    let Some(onnx) = model.onnx() else {
        return Ok(Vec::new());
    };
    let repo = models_dir.join(hub_dir_name(model.repo()));
    let mut found = Vec::new();
    let snapshots = match std::fs::read_dir(repo.join("snapshots")) {
        Ok(entries) => entries.collect::<io::Result<Vec<_>>>()?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(at(&repo.join("snapshots"), err)),
    };
    for snapshot in snapshots {
        // A linked folder leads out of our cache.
        if !snapshot.file_type()?.is_dir() {
            continue;
        }
        let file = snapshot.path().join(onnx.path);
        let folder = file.parent().unwrap_or(&file);
        if folder.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            found.push(file);
        }
    }
    // The cache names the content of a large file by its SHA-256.
    let blobs = repo.join("blobs");
    found.push(blobs.join(onnx.sha256));
    found.push(blobs.join(format!("{}.incomplete", onnx.sha256)));
    // From a replacement that broke off.
    found.push(models_dir.join(NEW_FILES).join(hub_dir_name(model.repo())));
    found.retain(|path| path.symlink_metadata().is_ok());
    Ok(found)
}

/// Removes everything [`onnx_files_in_cache`] finds; `false` when there was
/// nothing. Only for Crystalline's own cache, never for a folder the user
/// provides.
pub fn remove_onnx_file<'a>(
    models_dir: &Path,
    model: impl Into<AddOnModel<'a>>,
) -> io::Result<bool> {
    let model = model.into();
    let waiting = clear_waiting(models_dir, model)?;
    Ok(remove_cached(models_dir, model, None)? || waiting)
}

/// [`remove_onnx_file`] without the file that waits and without `keep`.
fn remove_cached(
    models_dir: &Path,
    model: AddOnModel<'_>,
    keep: Option<&Path>,
) -> io::Result<bool> {
    let mut removed = false;
    let waiting = models_dir.join(NEW_FILES).join(hub_dir_name(model.repo()));
    for path in onnx_files_in_cache(models_dir, model)? {
        if path == waiting || Some(path.as_path()) == keep {
            continue;
        }
        removed |= remove_file(&path)?;
        // Only the folder of a snapshot, and only when it is empty now.
        if let Some(folder) = path.parent()
            && !folder.ends_with("blobs")
        {
            let _ = std::fs::remove_dir(folder);
        }
    }
    Ok(removed)
}

/// Removes a file, or a folder of ours with everything in it.
fn remove_file(path: &Path) -> io::Result<bool> {
    let is_folder = path.symlink_metadata().is_ok_and(|found| found.is_dir());
    let removed = if is_folder {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match removed {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(at(path, err)),
    }
}

/// The error with the path it is about.
fn at(path: &Path, err: io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::{Architecture, OnnxFile, local_model};

    /// The SHA-256 of `good`.
    const GOOD: &str = "770e607624d689265ca6c44884d0807d9b054d23c473c106c72be9de08b7376c";

    fn model() -> LocalModel {
        LocalModel {
            id: "small",
            repo: "test/small",
            revision: "1111111111111111111111111111111111111111",
            dims: 1,
            architecture: Architecture::Bert,
            query_prefix: "",
            files: &["config.json", "tokenizer.json", "model.safetensors"],
            download_mb: 1,
            onnx: Some(OnnxFile {
                path: "onnx/model.onnx",
                sha256: GOOD,
                download_mb: 1,
            }),
            line_similarity_floor: None,
        }
    }

    /// A snapshot of `commit` with the model's files and, when given, an
    /// ONNX file of that content.
    fn snapshot(cache: &Path, commit: &str, weights: &str, onnx: Option<&str>) -> PathBuf {
        let model = model();
        for name in model.files {
            let path = snapshot_file(cache, model.repo, commit, name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, weights).unwrap();
        }
        let path = snapshot_file(cache, model.repo, commit, "onnx/model.onnx");
        if let Some(content) = onnx {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
        }
        path
    }

    fn state(cache: &Path) -> OnnxFileState {
        check_onnx_file(cache, &model()).unwrap().state
    }

    #[test]
    fn the_file_is_checked_where_the_loader_looks() {
        let cache = tempfile::tempdir().unwrap();
        assert_eq!(state(cache.path()), OnnxFileState::Missing);
        let pinned = model().revision;
        let path = snapshot(cache.path(), pinned, "w", None);
        assert_eq!(state(cache.path()), OnnxFileState::Missing);
        snapshot(cache.path(), pinned, "w", Some("bad"));
        assert_eq!(state(cache.path()), OnnxFileState::WrongContent);
        snapshot(cache.path(), pinned, "w", Some("good"));
        assert_eq!(
            check_onnx_file(cache.path(), &model()),
            Some(OnnxFileCheck {
                path,
                state: OnnxFileState::Good
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_read_is_not_called_wrong() {
        use std::os::unix::fs::PermissionsExt;
        let cache = tempfile::tempdir().unwrap();
        let path = snapshot(cache.path(), model().revision, "w", Some("good"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads everything.
        if std::fs::File::open(&path).is_err() {
            assert_eq!(state(cache.path()), OnnxFileState::Unreadable);
        }
    }

    /// A download into the folder that waits, with this content.
    async fn fetched(folder: PathBuf, content: &str) -> Result<PathBuf> {
        Ok(snapshot(&folder, model().revision, "", Some(content)))
    }

    #[tokio::test]
    async fn a_bad_file_goes_only_after_the_new_one_was_checked() {
        let cache = tempfile::tempdir().unwrap();
        let path = snapshot(cache.path(), model().revision, "w", Some("bad"));
        let there = || std::fs::read_to_string(&path).unwrap();
        let waiting = cache.path().join(NEW_FILES);

        let offline = |_| async {
            assert_eq!(there(), "bad", "it is still there during the download");
            Err(IndexError::Embedding("offline".to_string()))
        };
        let model = model();
        let err = replace_with(cache.path(), (&model).into(), offline).await;
        assert!(err.unwrap_err().to_string().contains("offline"));
        assert_eq!(there(), "bad");
        let wrong = |folder| fetched(folder, "bad too");
        assert!(
            replace_with(cache.path(), (&model).into(), wrong)
                .await
                .is_err()
        );
        assert_eq!(there(), "bad");
        assert!(!waiting.exists());

        let good = |folder| fetched(folder, "good");
        replace_with(cache.path(), (&model).into(), good)
            .await
            .unwrap();
        assert_eq!(there(), "good");
        assert_eq!(state(cache.path()), OnnxFileState::Good);
        assert!(!waiting.exists());

        // What a replacement that broke off left goes with the rest.
        std::fs::create_dir_all(waiting.join("models--test--small/more")).unwrap();
        assert!(remove_onnx_file(cache.path(), &model).unwrap());
        assert!(!waiting.exists() && !path.exists());
    }

    #[tokio::test]
    async fn a_good_download_that_cannot_be_put_in_place_waits_for_the_next_try() {
        let cache = tempfile::tempdir().unwrap();
        let (model, waiting) = (model(), cache.path().join(NEW_FILES));
        let path = snapshot(cache.path(), model.revision, "w", None);
        // Nothing can be moved over a folder that is not empty.
        std::fs::create_dir_all(path.join("more")).unwrap();
        let good = |folder| fetched(folder, "good");
        assert!(
            replace_with(cache.path(), (&model).into(), good)
                .await
                .is_err()
        );
        let lock = lock_onnx_files(cache.path()).unwrap();
        assert!(settle_new_files(&lock, cache.path(), &model).is_err());
        let left = snapshot_file(&waiting, model.repo, model.revision, "onnx/model.onnx");
        assert_eq!(std::fs::read_to_string(left).unwrap(), "good");

        std::fs::remove_dir_all(&path).unwrap();
        std::fs::write(&path, "bad").unwrap();
        settle_new_files(&lock, cache.path(), &model).unwrap();
        assert_eq!(state(cache.path()), OnnxFileState::Good);
        assert!(!waiting.exists());
    }

    #[test]
    fn what_a_replacement_left_is_cleared_and_used_only_when_it_is_good() {
        for (left, there, after) in [
            ("bad", None, OnnxFileState::Missing),
            ("bad", Some("bad"), OnnxFileState::WrongContent),
            ("good", None, OnnxFileState::Good),
            ("bad", Some("good"), OnnxFileState::Good),
        ] {
            let cache = tempfile::tempdir().unwrap();
            let waiting = cache.path().join(NEW_FILES);
            snapshot(cache.path(), model().revision, "w", there);
            snapshot(&waiting, model().revision, "w", Some(left));
            let lock = lock_onnx_files(cache.path()).unwrap();
            settle_new_files(&lock, cache.path(), &model()).unwrap();
            assert_eq!(state(cache.path()), after, "{left} {there:?}");
            assert!(!waiting.exists());
        }
    }

    #[test]
    fn a_second_install_hears_of_the_first() {
        let folder = tempfile::tempdir().unwrap();
        let cache = folder.path().join("models");
        let first = lock_onnx_files(&cache).unwrap();
        let second = lock_onnx_files(&cache).unwrap_err().to_string();
        assert!(
            second.contains("another crystalline gpu install is running"),
            "{second}"
        );
        drop(first);
        lock_onnx_files(&cache).unwrap();
        // The lock is no file of a model.
        assert!(!remove_onnx_file(&cache, &model()).unwrap());
    }

    /// The cache links a file in a snapshot to its content.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_new_file_replaces_the_link_and_not_what_it_leads_to() {
        use std::os::unix::fs::symlink;
        let cache = tempfile::tempdir().unwrap();
        let outside = cache.path().join("outside");
        std::fs::write(&outside, "bad").unwrap();
        let blobs = cache.path().join("models--test--small/blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::write(blobs.join(GOOD), "bad").unwrap();
        let path = snapshot(cache.path(), model().revision, "w", None);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for target in [&outside, &blobs.join(GOOD)] {
            let _ = std::fs::remove_file(&path);
            symlink(target, &path).unwrap();
            let good = |folder| fetched(folder, "good");
            replace_with(cache.path(), (&model()).into(), good)
                .await
                .unwrap();
            assert!(path.symlink_metadata().unwrap().is_file());
            assert_eq!(state(cache.path()), OnnxFileState::Good);
        }
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "bad");
        assert!(!blobs.join(GOOD).exists());
    }

    #[test]
    fn an_older_model_in_use_is_its_own_state() {
        let cache = tempfile::tempdir().unwrap();
        let older = "2222222222222222222222222222222222222222";
        snapshot(cache.path(), older, "old one", None);
        assert_eq!(state(cache.path()), OnnxFileState::Missing);
        // The pinned commit is there and has other weights.
        snapshot(cache.path(), model().revision, "new", Some("good"));
        assert_eq!(state(cache.path()), OnnxFileState::OlderModel);
        // With the same weights the pinned one is used.
        snapshot(cache.path(), older, "new", None);
        assert_eq!(state(cache.path()), OnnxFileState::Good);
    }

    #[test]
    fn a_model_without_such_a_file_has_no_check_and_nothing_to_remove() {
        let cache = tempfile::tempdir().unwrap();
        let bge = local_model("bge-small-en-v1.5").unwrap();
        assert_eq!(check_onnx_file(cache.path(), bge), None);
        assert!(!remove_onnx_file(cache.path(), bge).unwrap());
    }

    #[test]
    fn only_the_onnx_file_is_removed() {
        let cache = tempfile::tempdir().unwrap();
        assert!(!remove_onnx_file(cache.path(), &model()).unwrap());
        let older = "2222222222222222222222222222222222222222";
        let repo = cache.path().join("models--test--small");
        let blobs = repo.join("blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::write(blobs.join(GOOD), "good").unwrap();
        std::fs::write(blobs.join(format!("{GOOD}.incomplete")), "go").unwrap();
        std::fs::write(blobs.join("another"), "w").unwrap();
        for commit in [older, model().revision] {
            snapshot(cache.path(), commit, "w", Some("good"));
        }
        std::fs::write(repo.join("snapshots").join(older).join("onnx/more"), "").unwrap();

        assert!(remove_onnx_file(cache.path(), &model()).unwrap());
        assert_eq!(state(cache.path()), OnnxFileState::Missing);
        assert!(!blobs.join(GOOD).exists());
        assert!(!blobs.join(format!("{GOOD}.incomplete")).exists());
        assert!(
            onnx_files_in_cache(cache.path(), &model())
                .unwrap()
                .is_empty()
        );
        assert!(blobs.join("another").exists());
        for commit in [older, model().revision] {
            let snapshot = repo.join("snapshots").join(commit);
            for name in model().files {
                assert!(snapshot.join(name).is_file(), "{name}");
            }
            assert!(!snapshot.join("onnx/model.onnx").exists());
            // A folder that holds something else stays.
            assert_eq!(snapshot.join("onnx").exists(), commit == older);
        }
        assert!(!remove_onnx_file(cache.path(), &model()).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_goes_with_its_content_and_a_foreign_file_stays() {
        use std::os::unix::fs::symlink;
        let cache = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("model.onnx"), "good").unwrap();
        let path = snapshot(cache.path(), model().revision, "w", None);
        let folder = path.parent().unwrap();
        // The whole folder is a link: nothing behind it is ours.
        symlink(outside.path(), folder).unwrap();
        assert!(!remove_onnx_file(cache.path(), &model()).unwrap());
        assert!(outside.path().join("model.onnx").exists());
        // The file alone is one: only the link goes.
        std::fs::remove_file(folder).unwrap();
        std::fs::create_dir(folder).unwrap();
        symlink(outside.path().join("model.onnx"), &path).unwrap();
        assert!(remove_onnx_file(cache.path(), &model()).unwrap());
        assert!(path.symlink_metadata().is_err());
        assert!(outside.path().join("model.onnx").exists());
    }

    /// The contradiction model has no older version in use: its loader takes
    /// the pinned commit alone.
    #[test]
    fn the_file_of_the_contradiction_model_is_checked_and_removed_the_same_way() {
        let cache = tempfile::tempdir().unwrap();
        let nli = NliModel {
            onnx: model().onnx,
            ..crate::nli::NLI_MODELS[0]
        };
        let state = || check_onnx_file(cache.path(), &nli).unwrap().state;
        let write = |commit: &str, file: &str, content: &str| {
            let path = snapshot_file(cache.path(), nli.repo, commit, file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            path
        };
        for file in nli.files {
            write("2222222222222222222222222222222222222222", file, "old");
        }
        assert_eq!(state(), OnnxFileState::Missing);
        write(nli.revision, "onnx/model.onnx", "bad");
        assert_eq!(state(), OnnxFileState::WrongContent);
        let file = write(nli.revision, "onnx/model.onnx", "good");
        let weights = write(nli.revision, "model.safetensors", "w");
        assert_eq!(state(), OnnxFileState::Good);
        assert_eq!(
            onnx_files_in_cache(cache.path(), &nli).unwrap(),
            std::slice::from_ref(&file)
        );
        assert!(remove_onnx_file(cache.path(), &nli).unwrap());
        assert!(!file.exists() && weights.is_file());
    }

    /// The hub cache of `cache` with this content as the model's file.
    fn onnx_of(cache: &Path, model: AddOnModel<'_>, content: &str) -> PathBuf {
        let path = snapshot_file(cache, model.repo(), model.revision(), "onnx/model.onnx");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    /// One install brings both files, one after the other. What waits for the
    /// second one is not lost over the first.
    #[tokio::test]
    async fn the_file_that_waits_for_one_model_stays_while_the_other_is_replaced() {
        let nli = NliModel {
            onnx: model().onnx,
            ..crate::nli::NLI_MODELS[0]
        };
        let model = model();
        let (first, second) = (AddOnModel::from(&model), AddOnModel::from(&nli));
        for (one, other) in [(first, second), (second, first)] {
            let cache = tempfile::tempdir().unwrap();
            let waiting = cache.path().join(NEW_FILES);
            let waits = onnx_of(&waiting, other, "good");
            onnx_of(cache.path(), other, "bad");
            let path = onnx_of(cache.path(), one, "bad");
            let state = |model| check_onnx_file(cache.path(), model).unwrap().state;

            let lock = lock_onnx_files(cache.path()).unwrap();
            settle_new_files(&lock, cache.path(), one).unwrap();
            assert_eq!(state(one), OnnxFileState::WrongContent);
            let good = |folder: PathBuf| async move { Ok(onnx_of(&folder, one, "good")) };
            replace_with(cache.path(), one, good).await.unwrap();
            assert_eq!(state(one), OnnxFileState::Good);
            assert!(waits.is_file(), "{}", other.id());

            assert!(remove_onnx_file(cache.path(), one).unwrap());
            assert!(!path.exists() && waits.is_file());
            settle_new_files(&lock, cache.path(), other).unwrap();
            assert_eq!(state(other), OnnxFileState::Good);
            assert!(!waiting.exists());
        }
    }
}
