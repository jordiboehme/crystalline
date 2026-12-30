//! The optional GPU add-on for Windows x64: which files it holds and what
//! each of them must hash to.
//!
//! The add-on is a zip of its own on the release page. `scripts/gpu-addon.sh`
//! builds it from pinned Microsoft packages, and `addon/pins.txt` is the one
//! table of its files: the script reads it at build time and this module
//! compiles it in, so the binary knows every file before it ever sees one.
//!
//! The rest is the pure part of the add-on's manager: it checks the files on
//! disk ([`inspect`]), installs them from a zip ([`install_from_zip`]) and
//! removes them ([`remove`], [`remove_other_versions`]). The files are loaded
//! into our process, so the zip and the folder count as hostile: only the
//! compiled-in table says what is good.
//!
//! On disk, under the state folder:
//!
//! ```text
//! addons/.gpu.lock              held by whoever changes anything below
//! addons/gpu/<add-on version>/  one installed version
//! addons/gpu/.staging-<random>  an install that is not finished
//! addons/gpu/.old-<random>      a folder on its way out
//! ```
//!
//! The two dot folders are made only under the lock, and the system drops the
//! lock when its holder dies. So whoever holds the lock knows that every dot
//! folder it finds was left by a run that died, and removes it.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::config::write_fence;
use crate::update::Sha256Digest;

/// The version of the add-on this build works with, the one `pins.txt`
/// names. It changes when a pinned package does, not with every release.
pub const ADDON_VERSION: &str = "ort1.32.0-webgpu0.6.0";

const PINS: &str = include_str!("addon/pins.txt");

/// One file of the add-on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedFile {
    /// The file's name in the add-on, which has no folders.
    pub name: &'static str,
    /// What its bytes must hash to.
    pub sha256: Sha256Digest,
    /// Its size.
    pub bytes: u64,
}

/// Every file of the add-on except its `manifest.json`: the three DLLs and
/// the licence texts.
pub fn pinned_files() -> &'static [PinnedFile] {
    static FILES: LazyLock<Vec<PinnedFile>> =
        LazyLock::new(|| parse_pins(PINS).expect("the compiled-in pin table parses"));
    &FILES
}

/// The release asset that holds the add-on, for a Crystalline version
/// without its `v`.
pub fn addon_asset_name(version: &str) -> String {
    format!("crystalline-gpu-v{version}-windows-amd64.zip")
}

/// Reads the table; the comment at its top explains the three kinds of line.
/// Anything it does not know is an error, so a typo fails the tests instead
/// of dropping a file.
fn parse_pins(text: &'static str) -> Result<Vec<PinnedFile>, String> {
    let mut version = None;
    let mut in_package = false;
    let mut files: Vec<PinnedFile> = Vec::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |why: &str| format!("{why}: {line}");
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            ["version", found] => {
                if version.replace(found).is_some() {
                    return Err(bad("a second version"));
                }
            }
            ["package", url, sha256] => {
                if !url.starts_with("https://") || Sha256Digest::from_hex(sha256).is_none() {
                    return Err(bad("not an https address and a sha256"));
                }
                in_package = true;
            }
            [sha256, bytes, name, _path] => {
                if !in_package {
                    return Err(bad("a file with no package above it"));
                }
                if !is_plain_name(name) {
                    return Err(bad("not a plain file name"));
                }
                // Windows folders ignore case.
                if files.iter().any(|f| f.name.eq_ignore_ascii_case(name)) {
                    return Err(bad("a name that is there already"));
                }
                files.push(PinnedFile {
                    name,
                    sha256: Sha256Digest::from_hex(sha256).ok_or_else(|| bad("not a sha256"))?,
                    bytes: bytes.parse().map_err(|_| bad("not a size"))?,
                });
            }
            _ => return Err(bad("not a line of the pin table")),
        }
    }
    if version != Some(ADDON_VERSION) {
        return Err(format!("the table is for {version:?}, not {ADDON_VERSION}"));
    }
    if files.is_empty() {
        return Err("the table names no file".to_string());
    }
    Ok(files)
}

/// Whether `name` is a file name with no folder in it.
fn is_plain_name(name: &str) -> bool {
    !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// The one file of the zip that is not in the table. Only its version is
/// read; its digests are never trusted.
const MANIFEST: &str = "manifest.json";

/// The most that is unpacked of [`MANIFEST`].
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

/// The file in an installed folder that holds the sha256 of its zip.
const INSTALLED_FROM: &str = "installed-from";

const LOCK_FILE: &str = ".gpu.lock";
const STAGING_PREFIX: &str = ".staging-";
const OLD_PREFIX: &str = ".old-";

/// How long an install or a removal waits for another one to end.
const LOCK_WAIT: Duration = Duration::from_secs(30);
const LOCK_POLL: Duration = Duration::from_millis(50);

/// What [`inspect`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddonState {
    /// No add-on is installed.
    Absent,
    /// Only add-ons for other Crystalline versions are installed: the names
    /// of their folders, sorted.
    OtherVersion {
        /// The folder names, which are add-on versions.
        found: Vec<String>,
    },
    /// The folder of this version is there and may not be used.
    Damaged {
        /// The first file with a problem, or the name of the folder when the
        /// problem is the folder itself.
        file: String,
        /// What is wrong with it.
        problem: FileProblem,
    },
    /// Every pinned file is there and has the pinned content.
    Ready {
        /// The folder with the files.
        dir: PathBuf,
    },
}

/// What is wrong with one file of the add-on. The text reads on after the
/// file's name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileProblem {
    /// It is not there.
    #[error("is missing")]
    Missing,
    /// It has another size than the pinned one.
    #[error("has the wrong size")]
    WrongSize,
    /// It has the pinned size and another content.
    #[error("has the wrong content")]
    WrongDigest,
    /// It is not part of the add-on, or it is a link or a folder where a
    /// plain file belongs.
    #[error("does not belong there")]
    Foreign,
    /// It could not be read, with the system's reason.
    #[error("cannot be read: {0}")]
    Unreadable(String),
}

/// Why an add-on zip was not installed. What was installed before is then
/// still there, unchanged.
#[derive(Debug, thiserror::Error)]
pub enum AddonError {
    /// The bytes are not a zip this can read.
    #[error("the file is not a usable add-on zip: {0}")]
    BadZip(String),
    /// The zip holds the add-on for another Crystalline version.
    #[error("the zip holds the add-on {found}, this version of Crystalline needs {ADDON_VERSION}")]
    OtherVersion {
        /// The version its manifest names, made safe to print.
        found: String,
    },
    /// A file of the zip is not what the compiled-in table asks for.
    #[error("the add-on zip was refused: {file} {problem}")]
    BadFile {
        /// Its name, made safe to print.
        file: String,
        /// What is wrong with it.
        problem: FileProblem,
    },
    /// Another process installs or removes the add-on.
    #[error("another process is installing or removing the add-on, try again when it is done")]
    Busy,
    /// The installed files are damaged and loaded by a program, so they
    /// cannot be replaced.
    #[error("{} is in use by a running program, stop Crystalline and try again", .0.display())]
    InUse(PathBuf),
    /// A file or folder could not be written.
    #[error("the add-on could not be written to {}: {source}", path.display())]
    Io {
        /// The file or folder.
        path: PathBuf,
        /// The system's reason.
        source: io::Error,
    },
}

/// The folder of the add-on, which holds one folder for each version.
pub fn addon_root(state_dir: &Path) -> PathBuf {
    state_dir.join("addons").join("gpu")
}

/// The folder of the add-on version this build works with.
pub fn addon_dir(state_dir: &Path) -> PathBuf {
    addon_root(state_dir).join(ADDON_VERSION)
}

/// Checks the installed add-on against the compiled-in table, every byte of
/// every file. It never fails: whatever cannot be read is a problem in the
/// answer.
pub fn inspect(state_dir: &Path) -> AddonState {
    inspect_with(pinned_files(), state_dir)
}

/// [`inspect`] against another table, for tests.
#[doc(hidden)]
pub fn inspect_with(table: &[PinnedFile], state_dir: &Path) -> AddonState {
    let root = addon_root(state_dir);
    let dir = addon_dir(state_dir);
    for (path, name) in [(&root, "gpu"), (&dir, ADDON_VERSION)] {
        let problem = match Kind::of(path) {
            Ok(Kind::Folder) => continue,
            Ok(Kind::Nothing) => return other_versions(&root),
            Ok(Kind::File | Kind::Other) => FileProblem::Foreign,
            Err(err) => unreadable(&err),
        };
        return AddonState::Damaged {
            file: name.to_string(),
            problem,
        };
    }
    match check_folder(table, &dir) {
        Ok(()) => AddonState::Ready { dir },
        Err((file, problem)) => AddonState::Damaged { file, problem },
    }
}

/// The sha256 of the zip the installed add-on of this version came from.
/// `None` when that is not known. It says nothing about the files, which
/// only [`inspect`] checks.
pub fn installed_from(state_dir: &Path) -> Option<Sha256Digest> {
    let path = addon_dir(state_dir).join(INSTALLED_FROM);
    if !matches!(Kind::of(&path), Ok(Kind::File)) {
        return None;
    }
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(100)
        .read_to_string(&mut text)
        .ok()?;
    Sha256Digest::from_hex(text.trim())
}

/// Installs the add-on from the bytes of its zip and returns its folder. The
/// zip must hold the add-on of this build and exactly its files; each is
/// checked against the compiled-in table while it is unpacked, and no more
/// than its pinned size is ever unpacked.
///
/// The files are written to a folder beside the final one, which takes its
/// name only when all are good. So a run that fails or dies never leaves
/// half an add-on under the final name. A folder that is ready stays as it
/// is, and a damaged one is replaced.
pub fn install_from_zip(zip_bytes: &[u8], state_dir: &Path) -> Result<PathBuf, AddonError> {
    install_from_zip_with(pinned_files(), zip_bytes, state_dir)
}

/// [`install_from_zip`] against another table, for tests.
#[doc(hidden)]
pub fn install_from_zip_with(
    table: &[PinnedFile],
    zip_bytes: &[u8],
    state_dir: &Path,
) -> Result<PathBuf, AddonError> {
    install(table, zip_bytes, state_dir, LOCK_WAIT, &file_in_use)
}

/// Removes every version of the add-on; `false` when there was nothing. A
/// file that a program has loaded cannot be deleted on Windows: then this is
/// an [`io::ErrorKind::ResourceBusy`] error and nothing was removed.
pub fn remove(state_dir: &Path) -> io::Result<bool> {
    remove_all(state_dir, LOCK_WAIT, &file_in_use)
}

/// Removes the folders of other add-on versions and what a run that died
/// left behind. Best effort: a folder in use stays for the next time, and
/// nothing happens while another process installs or removes the add-on.
pub fn remove_other_versions(state_dir: &Path) {
    remove_others(state_dir, &file_in_use);
}

/// Finds a file under a folder that cannot be deleted now because a program
/// has it loaded.
type InUse<'a> = &'a dyn Fn(&Path) -> Option<PathBuf>;

fn install(
    table: &[PinnedFile],
    zip_bytes: &[u8],
    state_dir: &Path,
    wait: Duration,
    in_use: InUse<'_>,
) -> Result<PathBuf, AddonError> {
    // Everything that can be said without unpacking comes first.
    let mut zip = open_zip(table, zip_bytes)?;
    let dir = addon_dir(state_dir);
    let ready = || matches!(inspect_with(table, state_dir), AddonState::Ready { .. });
    if ready() {
        return Ok(dir);
    }

    let root = addon_root(state_dir);
    let io_at = |path: &Path| {
        let path = path.to_path_buf();
        move |source| AddonError::Io { path, source }
    };
    write_fence::check_io(write_fence::fence(), &root).map_err(io_at(&root))?;
    // The state folder is private to its owner, also when this is the first
    // thing that needs it.
    crate::owner_only::ensure_private_dir(state_dir).map_err(io_at(state_dir))?;
    let addons = root.parent().unwrap_or(state_dir);
    std::fs::create_dir_all(addons).map_err(io_at(addons))?;
    let _lock = take_lock(&root, wait)
        .map_err(io_at(&root))?
        .ok_or(AddonError::Busy)?;
    // The process that held the lock may have installed it.
    if ready() {
        return Ok(dir);
    }

    if !matches!(Kind::of(&root), Ok(Kind::Folder | Kind::Nothing)) {
        // A file or a link in place of our folder.
        delete(&root).map_err(io_at(&root))?;
    }
    crate::owner_only::ensure_private_dir(&root).map_err(io_at(&root))?;
    remove_leftovers(&root);

    let staging = Staging(root.join(random_name(STAGING_PREFIX)));
    std::fs::create_dir(&staging.0).map_err(io_at(&staging.0))?;
    for pinned in table {
        unpack(&mut zip, pinned, &staging.0)?;
    }
    let from = staging.0.join(INSTALLED_FROM);
    let digest = Sha256Digest::of(zip_bytes);
    write_new(&from)
        .and_then(|mut file| {
            file.write_all(format!("{}\n", digest.hex()).as_bytes())?;
            file.sync_all()
        })
        .map_err(io_at(&from))?;
    // Once more from the disk: a virus scanner may have taken a file away.
    check_folder(table, &staging.0).map_err(|(file, problem)| AddonError::Io {
        path: staging.0.join(&file),
        source: io::Error::other(format!("the file just written {problem}")),
    })?;
    sync_folder(&staging.0);

    if matches!(Kind::of(&dir), Ok(Kind::Folder))
        && let Some(file) = in_use(&dir)
    {
        return Err(AddonError::InUse(file));
    }
    put_in_place(&staging.0, &dir, &rename).map_err(|err| {
        if is_in_use(&err) {
            AddonError::InUse(dir.clone())
        } else {
            io_at(&dir)(err)
        }
    })?;
    sync_folder(&root);
    Ok(dir)
}

fn remove_all(state_dir: &Path, wait: Duration, in_use: InUse<'_>) -> io::Result<bool> {
    let root = addon_root(state_dir);
    if Kind::of(&root)? == Kind::Nothing {
        return Ok(false);
    }
    write_fence::check_io(write_fence::fence(), &root)?;
    let Some(_lock) = take_lock(&root, wait)? else {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            AddonError::Busy.to_string(),
        ));
    };
    match Kind::of(&root)? {
        Kind::Nothing => return Ok(false),
        Kind::Folder => {}
        Kind::File | Kind::Other => return delete(&root).map(|()| true),
    }
    if let Some(file) = in_use(&root) {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            AddonError::InUse(file).to_string(),
        ));
    }
    // The version folders lose their names first, so a removal that fails
    // halfway leaves files nobody looks for and no damaged add-on.
    let found = std::fs::read_dir(&root)?.collect::<io::Result<Vec<_>>>()?;
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for entry in &found {
        if is_leftover(&entry.file_name()) || !matches!(Kind::of(&entry.path()), Ok(Kind::Folder)) {
            continue;
        }
        let old = root.join(random_name(OLD_PREFIX));
        if let Err(err) = rename(&entry.path(), &old) {
            for (name, old) in &moved {
                let _ = rename(old, name);
            }
            return Err(err);
        }
        moved.push((entry.path(), old));
    }
    std::fs::remove_dir_all(&root)?;
    Ok(!found.is_empty())
}

fn remove_others(state_dir: &Path, in_use: InUse<'_>) {
    let root = addon_root(state_dir);
    // A linked root leads out of our folder.
    if !matches!(Kind::of(&root), Ok(Kind::Folder))
        || write_fence::check_io(write_fence::fence(), &root).is_err()
    {
        return;
    }
    let Ok(Some(_lock)) = take_lock(&root, Duration::ZERO) else {
        return;
    };
    remove_leftovers(&root);
    for (name, path) in entries(&root) {
        // Folders and links. A plain file is no version and stays.
        if name == ADDON_VERSION || matches!(Kind::of(&path), Ok(Kind::File)) {
            continue;
        }
        if in_use(&path).is_some() {
            continue;
        }
        let old = root.join(random_name(OLD_PREFIX));
        if rename(&path, &old).is_ok() {
            let _ = delete(&old);
        }
    }
}

/// What lies at a path, links not followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Nothing,
    Folder,
    File,
    /// A link (on Windows also a junction) or a device.
    Other,
}

impl Kind {
    fn of(path: &Path) -> io::Result<Self> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => Ok(Self::Folder),
            Ok(meta) if meta.is_file() => Ok(Self::File),
            Ok(_) => Ok(Self::Other),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::Nothing),
            Err(err) => Err(err),
        }
    }
}

fn unreadable(err: &io::Error) -> FileProblem {
    FileProblem::Unreadable(err.to_string())
}

/// The state when the folder of this version is not there.
fn other_versions(root: &Path) -> AddonState {
    let mut found: Vec<String> = entries(root)
        .into_iter()
        .filter(|(name, path)| !name.starts_with('.') && matches!(Kind::of(path), Ok(Kind::Folder)))
        .map(|(name, _)| name)
        .collect();
    if found.is_empty() {
        return AddonState::Absent;
    }
    found.sort();
    AddonState::OtherVersion { found }
}

/// The names and paths in a folder, as far as it can be read.
fn entries(dir: &Path) -> Vec<(String, PathBuf)> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, entry.path())
        })
        .collect()
}

/// Whether the files in `dir` are those of `table`, else the first problem.
/// Any library beside them that is not in the table is one, because Windows
/// looks for the imports of a library beside it. So is any folder or link.
fn check_folder(table: &[PinnedFile], dir: &Path) -> Result<(), (String, FileProblem)> {
    let of_dir = |err: io::Error| {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        (name.into_owned(), unreadable(&err))
    };
    let mut foreign = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(of_dir)? {
        let entry = entry.map_err(of_dir)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let plain = entry.file_type().map_err(of_dir)?.is_file();
        let pinned = table.iter().any(|pinned| pinned.name == name);
        if !plain || (is_library(&name) && !pinned) {
            foreign.push(name);
        }
    }
    // The order of a folder's entries differs between systems.
    if let Some(name) = foreign.into_iter().min() {
        return Err((name, FileProblem::Foreign));
    }
    for pinned in table {
        if let Some(problem) = check_file(pinned, &dir.join(pinned.name)) {
            return Err((pinned.name.to_string(), problem));
        }
    }
    Ok(())
}

/// Whether Windows would take a file of this name for a DLL. It drops dots
/// and blanks at the end of a name.
fn is_library(name: &str) -> bool {
    let name = name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    name.ends_with(".dll")
}

fn check_file(pinned: &PinnedFile, path: &Path) -> Option<FileProblem> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Some(FileProblem::Missing),
        Err(err) => return Some(unreadable(&err)),
    };
    if !meta.is_file() {
        return Some(FileProblem::Foreign);
    }
    if meta.len() != pinned.bytes {
        return Some(FileProblem::WrongSize);
    }
    let read = File::open(path)
        .map_err(CopyError::Read)
        .and_then(|file| copy_hashed(file, pinned.bytes, |_| Ok(())));
    match read {
        Ok(copied) => copied.problem(pinned),
        Err(CopyError::Read(err) | CopyError::Write(err)) => Some(unreadable(&err)),
    }
}

/// What [`copy_hashed`] read.
struct Copied {
    bytes: u64,
    sha256: String,
}

impl Copied {
    fn problem(&self, pinned: &PinnedFile) -> Option<FileProblem> {
        if self.bytes != pinned.bytes {
            Some(FileProblem::WrongSize)
        } else if self.sha256 != pinned.sha256.hex() {
            Some(FileProblem::WrongDigest)
        } else {
            None
        }
    }
}

enum CopyError {
    Read(io::Error),
    Write(io::Error),
}

/// Reads `from` in small pieces, hands each to `write` and hashes them. It
/// stops one byte after `limit`, so a source that is too long shows it and
/// costs nothing more.
fn copy_hashed(
    from: impl Read,
    limit: u64,
    mut write: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<Copied, CopyError> {
    let mut from = from.take(limit.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut bytes = 0;
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(CopyError::Read(err)),
        };
        write(&buffer[..read]).map_err(CopyError::Write)?;
        hasher.update(&buffer[..read]);
        bytes += read as u64;
    }
    let sha256 = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(Copied { bytes, sha256 })
}

type Zip<'a> = zip::ZipArchive<io::Cursor<&'a [u8]>>;

/// Opens the zip and checks all that its list of entries and its manifest
/// say: exactly the files of `table` and the manifest, each once and plain,
/// and the add-on version of this build.
fn open_zip<'a>(table: &[PinnedFile], zip_bytes: &'a [u8]) -> Result<Zip<'a>, AddonError> {
    let mut zip = zip::ZipArchive::new(io::Cursor::new(zip_bytes))
        .map_err(|err| AddonError::BadZip(err.to_string()))?;
    // The reader keeps one entry of a name, so a second one shows only here.
    if zip.has_duplicate_names() {
        return Err(AddonError::BadZip("it holds a name twice".to_string()));
    }
    let mut names = Vec::new();
    for index in 0..zip.len() {
        let entry = zip
            .by_index_raw(index)
            .map_err(|err| AddonError::BadZip(err.to_string()))?;
        // Byte for byte, so a path or another case is never a known name.
        let known = std::iter::once(MANIFEST)
            .chain(table.iter().map(|pinned| pinned.name))
            .find(|known| known.as_bytes() == entry.name_raw());
        match known {
            Some(known) if entry.is_file() => names.push(known),
            _ => {
                return Err(AddonError::BadFile {
                    file: printable(&String::from_utf8_lossy(entry.name_raw())),
                    problem: FileProblem::Foreign,
                });
            }
        }
    }
    for name in std::iter::once(MANIFEST).chain(table.iter().map(|pinned| pinned.name)) {
        if !names.contains(&name) {
            return Err(AddonError::BadFile {
                file: name.to_string(),
                problem: FileProblem::Missing,
            });
        }
    }

    let mut manifest = Vec::new();
    read_entry(&mut zip, MANIFEST, MAX_MANIFEST_BYTES, |piece| {
        manifest.extend_from_slice(piece);
        Ok(())
    })?;
    if manifest.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(AddonError::BadFile {
            file: MANIFEST.to_string(),
            problem: FileProblem::WrongSize,
        });
    }
    #[derive(serde::Deserialize)]
    struct Manifest {
        version: String,
    }
    let manifest: Manifest = serde_json::from_slice(&manifest)
        .map_err(|err| AddonError::BadZip(format!("{MANIFEST}: {err}")))?;
    if manifest.version != ADDON_VERSION {
        return Err(AddonError::OtherVersion {
            found: printable(&manifest.version),
        });
    }
    Ok(zip)
}

/// A text out of the zip for a message: short, and with nothing in it that
/// steers a terminal.
fn printable(text: &str) -> String {
    text.chars()
        .take(100)
        .collect::<String>()
        .escape_debug()
        .to_string()
}

/// Unpacks one entry of the zip through `write`, up to one byte over
/// `limit`.
fn read_entry(
    zip: &mut Zip<'_>,
    name: &str,
    limit: u64,
    write: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<Copied, AddonError> {
    let entry = zip
        .by_name(name)
        .map_err(|err| AddonError::BadZip(format!("{name}: {err}")))?;
    copy_hashed(entry, limit, write).map_err(|err| match err {
        CopyError::Read(err) => AddonError::BadZip(format!("{name}: {err}")),
        CopyError::Write(source) => AddonError::Io {
            path: PathBuf::from(name),
            source,
        },
    })
}

/// Unpacks one file of the table into `staging` and checks it.
fn unpack(zip: &mut Zip<'_>, pinned: &PinnedFile, staging: &Path) -> Result<(), AddonError> {
    let path = staging.join(pinned.name);
    let io_error = |source| AddonError::Io {
        path: path.clone(),
        source,
    };
    let mut file = write_new(&path).map_err(io_error)?;
    let copied = read_entry(zip, pinned.name, pinned.bytes, |piece| {
        file.write_all(piece)
    })
    .map_err(|err| match err {
        AddonError::Io { source, .. } => io_error(source),
        other => other,
    })?;
    if let Some(problem) = copied.problem(pinned) {
        return Err(AddonError::BadFile {
            file: pinned.name.to_string(),
            problem,
        });
    }
    file.sync_all().map_err(io_error)
}

fn write_new(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// The folder an install writes to, removed when the install ends early.
/// After a good one it has the final name and this finds nothing.
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = delete(&self.0);
    }
}

fn random_name(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4().simple())
}

fn is_leftover(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    name.starts_with(STAGING_PREFIX) || name.starts_with(OLD_PREFIX)
}

/// Removes the dot folders of runs that died. Only under the lock.
fn remove_leftovers(root: &Path) {
    for (name, path) in entries(root) {
        if is_leftover(name.as_ref()) {
            let _ = delete(&path);
        }
    }
}

/// Deletes whatever lies at `path`. Of a link only the link goes, here and
/// anywhere below.
fn delete(path: &Path) -> io::Result<()> {
    match Kind::of(path)? {
        Kind::Nothing => Ok(()),
        Kind::Folder => std::fs::remove_dir_all(path),
        // Windows deletes a link to a folder the way it deletes a folder.
        Kind::Other if cfg!(windows) => {
            std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path))
        }
        Kind::File | Kind::Other => std::fs::remove_file(path),
    }
}

/// Gives the finished folder `staging` the name `dir`. What had that name
/// steps aside and comes back when the new folder cannot take its place.
fn put_in_place(
    staging: &Path,
    dir: &Path,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    if Kind::of(dir)? == Kind::Nothing {
        return rename(staging, dir);
    }
    let old = dir.with_file_name(random_name(OLD_PREFIX));
    rename(dir, &old)?;
    if let Err(err) = rename(staging, dir) {
        let _ = rename(&old, dir);
        return Err(err);
    }
    // What does not go now is a leftover for the next run.
    let _ = delete(&old);
    Ok(())
}

/// A rename that waits out a virus scanner, which on Windows holds files
/// open for a moment after they were written.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(err) if is_in_use(&err) && tries < 20 => tries += 1,
            done => return done,
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Whether Windows refused because a program uses the file:
/// `ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`, `ERROR_LOCK_VIOLATION`
/// or `ERROR_USER_MAPPED_FILE`.
fn is_in_use(err: &io::Error) -> bool {
    cfg!(windows) && matches!(err.raw_os_error(), Some(5 | 32 | 33 | 1224))
}

/// The first file under `dir` that a program has loaded. Windows refuses to
/// open such a file for writing, so this asks before anything is touched.
/// Other systems delete a loaded file without a problem.
fn file_in_use(dir: &Path) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    walkdir::WalkDir::new(dir)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .map(walkdir::DirEntry::into_path)
        .find(|path| {
            // Not 5: a file marked read-only gives that and can be replaced.
            OpenOptions::new()
                .write(true)
                .open(path)
                .is_err_and(|err| matches!(err.raw_os_error(), Some(32 | 33 | 1224)))
        })
}

/// Makes the names in a folder last through a power cut. Windows has no such
/// call and needs none.
fn sync_folder(dir: &Path) {
    if cfg!(unix)
        && let Ok(dir) = File::open(dir)
    {
        let _ = dir.sync_all();
    }
}

/// Takes the lock beside `root`, or `None` when another process still has it
/// after `wait`. It belongs to the open file, so it goes when the file is
/// dropped or its process dies. The file itself stays: deleting it would let
/// two processes hold two different locks.
fn take_lock(root: &Path, wait: Duration) -> io::Result<Option<File>> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.with_file_name(LOCK_FILE))?;
    let deadline = Instant::now() + wait;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(err)) => return Err(err),
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(LOCK_POLL.min(left));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "00000000000000000000000000000000000000000000000000000000000000ff";

    /// Parses a table of `lines`, where `HEX` stands for a digest.
    fn parse(lines: &[&str]) -> Result<Vec<PinnedFile>, String> {
        let text = lines.join("\n").replace("HEX", HEX);
        parse_pins(Box::leak(text.into_boxed_str()))
    }

    #[test]
    fn a_pin_line_gives_its_name_digest_and_size() {
        let version = format!("version {ADDON_VERSION}");
        let files = parse(&[
            "# a comment",
            &version,
            "",
            "package https://example.com/a.zip HEX",
            "HEX  12  a.dll  lib/a.dll",
        ])
        .unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "a.dll");
        assert_eq!(files[0].sha256.hex(), HEX);
        assert_eq!(files[0].bytes, 12);
    }

    #[test]
    fn a_pin_table_with_a_mistake_is_refused() {
        let version = format!("version {ADDON_VERSION}");
        let package = "package https://example.com/a.zip HEX";
        let file = "HEX  12  a.dll  lib/a.dll";
        let cases: [(&[&str], &str); 12] = [
            (&[package, file], "the table is for None"),
            (&["version other", package, file], "the table is for Some"),
            (&[&version, &version, package, file], "a second version"),
            (&[&version, file], "no package above it"),
            (&[&version, package], "names no file"),
            (
                &[&version, "package http://example.com HEX"],
                "not an https",
            ),
            (
                &[&version, "package https://example.com 12ab"],
                "not an https",
            ),
            (&[&version, package, "12ab 12 a.dll a.dll"], "not a sha256"),
            (&[&version, package, "HEX many a.dll a.dll"], "not a size"),
            (&[&version, package, "HEX 12 ../a.dll a.dll"], "not a plain"),
            (&[&version, package, file, "HEX 1 A.DLL a"], "there already"),
            (&[&version, package, "HEX 12 a.dll"], "not a line"),
        ];
        for (lines, why) in cases {
            let said = parse(lines).unwrap_err();
            assert!(said.contains(why), "{lines:?} gave {said}");
        }
    }

    const RUNTIME: &[u8] = b"runtime";

    fn small_table() -> Vec<PinnedFile> {
        vec![PinnedFile {
            name: "onnxruntime.dll",
            sha256: Sha256Digest::of(RUNTIME),
            bytes: RUNTIME.len() as u64,
        }]
    }

    fn small_zip() -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        let manifest = format!(r#"{{"version": "{ADDON_VERSION}"}}"#);
        for (name, bytes) in [
            (MANIFEST, manifest.as_bytes()),
            ("onnxruntime.dll", RUNTIME),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn nothing_in_use(_: &Path) -> Option<PathBuf> {
        None
    }

    /// A state folder with the small add-on in it.
    fn installed() -> tempfile::TempDir {
        let state = tempfile::tempdir().unwrap();
        install_from_zip_with(&small_table(), &small_zip(), state.path()).unwrap();
        state
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = entries(dir).into_iter().map(|(name, _)| name).collect();
        names.sort();
        names
    }

    #[test]
    fn nothing_changes_while_another_process_holds_the_lock() {
        let state = installed();
        let root = addon_root(state.path());
        let dll = addon_dir(state.path()).join("onnxruntime.dll");
        std::fs::write(&dll, "damaged").unwrap();
        // The other process is in the middle of its install.
        std::fs::create_dir(root.join(".staging-theirs")).unwrap();
        std::fs::create_dir(root.join("older")).unwrap();
        let before = names(&root);
        let lock = take_lock(&root, Duration::ZERO).unwrap().unwrap();

        let wait = Duration::from_millis(1);
        let err = install(
            &small_table(),
            &small_zip(),
            state.path(),
            wait,
            &nothing_in_use,
        )
        .unwrap_err();
        assert!(matches!(err, AddonError::Busy), "{err}");
        let err = remove_all(state.path(), wait, &nothing_in_use).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        remove_other_versions(state.path());
        assert_eq!(names(&root), before);
        assert_eq!(std::fs::read(&dll).unwrap(), b"damaged");

        drop(lock);
        remove_other_versions(state.path());
        assert_eq!(names(&root), [ADDON_VERSION]);
    }

    #[test]
    fn a_loaded_file_stops_an_install_and_a_removal_before_they_change_anything() {
        let state = installed();
        let root = addon_root(state.path());
        let dll = addon_dir(state.path()).join("onnxruntime.dll");
        std::fs::write(&dll, "damaged").unwrap();
        std::fs::create_dir(root.join("older")).unwrap();
        let before = names(&root);
        let loaded = |_: &Path| Some(dll.clone());

        let err = install(
            &small_table(),
            &small_zip(),
            state.path(),
            LOCK_WAIT,
            &loaded,
        )
        .unwrap_err();
        assert!(
            matches!(&err, AddonError::InUse(path) if *path == dll),
            "{err}"
        );
        let err = remove_all(state.path(), LOCK_WAIT, &loaded).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ResourceBusy);
        assert!(err.to_string().contains("onnxruntime.dll"), "{err}");
        remove_others(state.path(), &loaded);

        assert_eq!(names(&root), before);
        assert_eq!(std::fs::read(&dll).unwrap(), b"damaged");
    }

    #[test]
    fn a_folder_that_cannot_be_replaced_gets_its_name_back() {
        let root = tempfile::tempdir().unwrap();
        let (staging, dir) = (root.path().join("new"), root.path().join("version"));
        for (dir, text) in [(&staging, "new"), (&dir, "old")] {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("file"), text).unwrap();
        }
        let refuses = |from: &Path, to: &Path| {
            if from == staging {
                return Err(io::Error::other("refused"));
            }
            std::fs::rename(from, to)
        };
        put_in_place(&staging, &dir, &refuses).unwrap_err();
        assert_eq!(names(root.path()), ["new", "version"]);
        assert_eq!(std::fs::read(dir.join("file")).unwrap(), b"old");

        put_in_place(&staging, &dir, &rename).unwrap();
        assert_eq!(names(root.path()), ["version"]);
        assert_eq!(std::fs::read(dir.join("file")).unwrap(), b"new");
    }

    #[test]
    fn no_more_than_the_limit_is_unpacked() {
        let mut written = 0;
        let copied = copy_hashed(io::repeat(0), 200_000, |piece| {
            written += piece.len();
            Ok(())
        });
        assert!(copied.is_ok_and(|copied| copied.bytes == 200_001));
        assert_eq!(written, 200_001);
    }

    #[test]
    fn a_text_out_of_the_zip_is_safe_to_print() {
        assert_eq!(printable("a\x1b[2Jb\n"), "a\\u{1b}[2Jb\\n");
        assert_eq!(printable(&"x".repeat(5000)).len(), 100);
    }

    #[test]
    fn a_library_is_known_by_its_name_as_windows_reads_it() {
        for name in ["a.dll", "A.DLL", "a.dll.", "a.dll . "] {
            assert!(is_library(name), "{name}");
        }
        for name in ["a.txt", "dll", "a.dll.txt"] {
            assert!(!is_library(name), "{name}");
        }
    }

    /// Windows itself refuses to delete a file that runs, so a program
    /// started from the add-on's folder stands in for a loaded library.
    #[cfg(windows)]
    #[test]
    fn a_running_file_is_in_use_until_its_program_ends() {
        let state = installed();
        let dir = addon_dir(state.path());
        let program = dir.join("onnxruntime.dll");
        let cmd = Path::new(&std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("cmd.exe");
        std::fs::remove_file(&program).unwrap();
        std::fs::write(&program, std::fs::read(cmd).unwrap()).unwrap();
        assert_eq!(file_in_use(&dir), None);
        let mut running = std::process::Command::new(&program)
            .arg("/k")
            .current_dir(state.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let before = names(&dir);

        assert_eq!(file_in_use(&dir), Some(program.clone()));
        let refused = install_from_zip_with(&small_table(), &small_zip(), state.path());
        let not_removed = remove(state.path());
        let after = names(&dir);
        running.kill().unwrap();
        running.wait().unwrap();

        assert!(matches!(refused, Err(AddonError::InUse(_))), "{refused:?}");
        assert_eq!(not_removed.unwrap_err().kind(), io::ErrorKind::ResourceBusy);
        assert_eq!(after, before);
        assert!(remove(state.path()).unwrap());
        assert!(!addon_root(state.path()).exists());
    }

    /// A junction needs no special right, so anybody can plant one.
    #[cfg(windows)]
    #[test]
    fn a_junction_is_foreign_and_only_the_junction_goes() {
        let state = installed();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep"), "x").unwrap();
        let junction = |at: &Path| {
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(at)
                .arg(outside.path())
                .status()
                .unwrap();
            assert!(made.success());
        };
        let dir = addon_dir(state.path());
        junction(&dir.join("deep"));
        assert_eq!(
            inspect_with(&small_table(), state.path()),
            AddonState::Damaged {
                file: "deep".to_string(),
                problem: FileProblem::Foreign,
            }
        );
        junction(&addon_root(state.path()).join("older"));
        remove_other_versions(state.path());
        assert_eq!(names(&addon_root(state.path())), [ADDON_VERSION]);
        assert!(remove(state.path()).unwrap());

        std::fs::create_dir_all(addon_root(state.path()).parent().unwrap()).unwrap();
        junction(&addon_root(state.path()));
        assert!(remove(state.path()).unwrap());
        assert_eq!(names(outside.path()), ["keep"]);
    }
}
