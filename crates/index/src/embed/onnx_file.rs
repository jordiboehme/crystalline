//! The file of a model for ONNX Runtime, as `crystalline gpu` sees
//! it: is it there, fetch it, remove it.
//!
//! The loader only looks: it takes the file from beside the model files it
//! loads and never fetches it. So this looks in the same place, and a check
//! that says [`OnnxFileState::Good`] is one the loader agrees with.

use std::io;
use std::path::{Path, PathBuf};

use super::models::{
    LocalModel, OnnxFile, SnapshotChoice, choose_snapshot, hub_dir_name, sha256_file,
};
use crate::error::Result;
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
    /// It is there with another content, or cannot be read.
    WrongContent,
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
pub(crate) fn onnx_file(
    files: &crate::hub::HubFiles,
    onnx: &OnnxFile,
) -> std::result::Result<PathBuf, crate::device::CpuReason> {
    let there = files.snapshot_dir().ok().map(|dir| dir.join(onnx.path));
    there
        .filter(|path| sha256_file(path).as_deref() == Some(onnx.sha256))
        .ok_or_else(|| {
            crate::device::CpuReason::Fallback(
                "the model file for the add-on is missing, run crystalline gpu install".to_string(),
            )
        })
}

/// Looks for the model's file and reads it whole to check its digest, which
/// takes about a second. `None` for a model that has no such file. No network.
pub fn check_onnx_file<'a>(
    models_dir: &Path,
    model: impl Into<AddOnModel<'a>>,
) -> Option<OnnxFileCheck> {
    let model = model.into();
    let onnx = model.onnx()?;
    let choice = match model {
        AddOnModel::Embedding(model) => choose_snapshot(models_dir, model),
        // Its loader takes the pinned commit and never an older one.
        AddOnModel::Contradiction(_) => SnapshotChoice::Missing,
    };
    let (commit, older) = match choice {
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
    } else if !path.is_file() {
        OnnxFileState::Missing
    } else if sha256_file(&path).as_deref() == Some(onnx.sha256) {
        OnnxFileState::Good
    } else {
        OnnxFileState::WrongContent
    };
    Some(OnnxFileCheck { path, state })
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
        use crate::error::IndexError;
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
        Err(crate::error::IndexError::Unsupported(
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
    let mut removed = false;
    for path in onnx_files_in_cache(models_dir, model)? {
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

fn remove_file(path: &Path) -> io::Result<bool> {
    match std::fs::remove_file(path) {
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
}
