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
//!
//! `addons/gpu` and everything below it must be real: a link there is damage.
//! `addons` itself, like the state folder, may be a link, for somebody who
//! keeps it on another drive.
//!
//! Beside all this, the file `gpu-in-use` in the state folder remembers runs
//! that ended badly while a model was on the graphics card ([`CardUse`]).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::config::write_fence;
use crate::lock_file::lock_file;
use crate::update::Sha256Digest;
use crate::update::verify::printable;

mod marker;

pub use marker::{
    CardUse, GpuAllowed, MAX_BAD_ENDS, Marker, marker_path, on_start, read_marker, retry,
};

/// The version of the add-on this build works with, the one `pins.txt`
/// names. It changes when a pinned package does, not with every release.
///
/// Never go below ONNX Runtime 1.31: two sessions run on the card at once,
/// one for each model, and older versions do not support that.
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

/// Whether a folder has the name of an add-on version, as [`ADDON_VERSION`]
/// has: the versions of ONNX Runtime and of its plug-in. Any other folder is
/// not ours, so it counts as no add-on and is never removed. That holds for a
/// copy a person made too (`...-backup`). Windows folders ignore case.
fn is_version_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.strip_prefix("ort")
        .and_then(|rest| rest.split_once("-webgpu"))
        .is_some_and(|(runtime, plugin)| is_version(runtime) && is_version(plugin))
}

/// Digits and dots, and for a version before the final one a suffix like
/// `-rc.1`.
fn is_version(text: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let (numbers, suffix) = match text.split_once('-') {
        Some((numbers, suffix)) => (numbers, Some(suffix)),
        None => (text, None),
    };
    numbers.split('.').all(digits)
        && suffix.is_none_or(|suffix| {
            suffix.split_once('.').is_some_and(|(kind, number)| {
                matches!(kind, "alpha" | "beta" | "dev" | "rc") && digits(number)
            })
        })
}

/// The one file of the zip that is not in the table. Only its version is
/// read; its digests are never trusted.
const MANIFEST: &str = "manifest.json";

/// The most that is unpacked of [`MANIFEST`].
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

/// The file in an installed folder that holds the sha256 of its zip.
const INSTALLED_FROM: &str = "installed-from";

/// The name of the add-on's own folder.
const ROOT_NAME: &str = "gpu";
const LOCK_FILE: &str = ".gpu.lock";
const STAGING_PREFIX: &str = ".staging-";
const OLD_PREFIX: &str = ".old-";

/// How long an install or a removal waits for another one to end.
const LOCK_WAIT: Duration = Duration::from_secs(30);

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

/// One file of the installed add-on, as [`examine`] found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCheck {
    /// Its name.
    pub name: String,
    /// What is wrong with it, `None` when it is good.
    pub problem: Option<FileProblem>,
}

/// What [`examine`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Examination {
    /// The state of the add-on as a whole.
    pub state: AddonState,
    /// Every file that does not belong there, then every pinned file. Empty
    /// when this version has no folder that can be read.
    pub files: Vec<FileCheck>,
}

/// Why an add-on zip was not installed. What was installed before is then
/// still there. Only when the system refuses to replace a damaged folder and
/// then to give it its name back, no folder has the name; the error then says
/// both, and the next install cleans up.
#[derive(Debug, thiserror::Error)]
pub enum AddonError {
    /// The bytes are not a zip this can read.
    #[error("the file is not a usable add-on zip: {0}. Download {asset} again", asset = own_asset())]
    BadZip(String),
    /// The zip holds the add-on for another Crystalline version.
    #[error(
        "the zip holds the add-on {found}, this version of Crystalline needs {ADDON_VERSION}. \
         Download {asset}",
        asset = own_asset()
    )]
    OtherVersion {
        /// The version its manifest names, made safe to print.
        found: String,
    },
    /// A file of the zip is not what the compiled-in table asks for.
    #[error("the add-on zip was refused: {file} {problem}. Download {asset} again", asset = own_asset())]
    BadFile {
        /// Its name, made safe to print.
        file: String,
        /// What is wrong with it.
        problem: FileProblem,
    },
    /// Another process installs or removes the add-on.
    #[error("another process is installing or removing the add-on, try again when it is done")]
    Busy,
    /// Installed files cannot be replaced or removed, because a program has
    /// one of them loaded or open.
    #[error(
        "{} is in use: stop Crystalline, close every program and terminal that has the folder \
         open, and try again{}",
        path.display(),
        in_brackets(reason)
    )]
    InUse {
        /// The file or folder.
        path: PathBuf,
        /// The system's reason, when it gave one. "Access is denied" can also
        /// mean that this account may not change the folder.
        reason: Option<String>,
    },
    /// A file or folder could not be written, moved or removed.
    #[error("the add-on could not be changed at {}: {source}", path.display())]
    Io {
        /// The file or folder.
        path: PathBuf,
        /// The system's reason.
        source: io::Error,
    },
}

impl AddonError {
    /// The error for a failed change to what is installed at `path`.
    fn at(path: &Path, err: io::Error) -> Self {
        let path = path.to_path_buf();
        if is_in_use(&err) {
            Self::InUse {
                path,
                reason: Some(err.to_string()),
            }
        } else {
            Self::Io { path, source: err }
        }
    }

    /// This error with its text as an [`io::Error`] of the fitting kind.
    fn into_io(self) -> io::Error {
        let kind = match &self {
            Self::Busy => io::ErrorKind::WouldBlock,
            Self::InUse { .. } => io::ErrorKind::ResourceBusy,
            Self::Io { source, .. } => source.kind(),
            Self::BadZip(_) | Self::OtherVersion { .. } | Self::BadFile { .. } => {
                io::ErrorKind::InvalidData
            }
        };
        io::Error::new(kind, self.to_string())
    }
}

/// The add-on's release asset for this version of Crystalline.
fn own_asset() -> String {
    addon_asset_name(env!("CARGO_PKG_VERSION"))
}

fn in_brackets(reason: &Option<String>) -> String {
    reason
        .as_ref()
        .map(|reason| format!(" ({reason})"))
        .unwrap_or_default()
}

/// The folder of the add-on, which holds one folder for each version.
pub fn addon_root(state_dir: &Path) -> PathBuf {
    state_dir.join("addons").join(ROOT_NAME)
}

/// The folder of the add-on version this build works with.
pub fn addon_dir(state_dir: &Path) -> PathBuf {
    addon_root(state_dir).join(ADDON_VERSION)
}

/// Checks the installed add-on against the compiled-in table, every byte of
/// every file. It never fails: whatever cannot be read is a problem in the
/// answer.
///
/// One call reads about 53 MB, so it does not belong on an async thread or
/// into the answer to a status request. The answer is true for the moment of
/// the call only, and the files can change after it: ask directly before
/// loading them, and never load on an older answer.
pub fn inspect(state_dir: &Path) -> AddonState {
    examine(state_dir).state
}

/// [`inspect`] with every single file beside the state, at the same cost.
pub fn examine(state_dir: &Path) -> Examination {
    examine_in(pinned_files(), state_dir)
}

/// [`examine`] against another table.
#[cfg(any(test, feature = "testing"))]
pub fn examine_with(table: &[PinnedFile], state_dir: &Path) -> Examination {
    examine_in(table, state_dir)
}

/// [`inspect`] against another table.
#[cfg(any(test, feature = "testing"))]
pub fn inspect_with(table: &[PinnedFile], state_dir: &Path) -> AddonState {
    examine_in(table, state_dir).state
}

fn examine_in(table: &[PinnedFile], state_dir: &Path) -> Examination {
    let without_files = |state| Examination {
        state,
        files: Vec::new(),
    };
    let damaged = |file: &str, problem| AddonState::Damaged {
        file: file.to_string(),
        problem,
    };
    let root = addon_root(state_dir);
    let dir = addon_dir(state_dir);
    for (path, name) in [(&root, ROOT_NAME), (&dir, ADDON_VERSION)] {
        let problem = match Kind::of(path) {
            Ok(Kind::Folder) => continue,
            Ok(Kind::Nothing) => return without_files(other_versions(&root)),
            Ok(Kind::File | Kind::Other) => FileProblem::Foreign,
            Err(err) => unreadable(&err),
        };
        return without_files(damaged(name, problem));
    }
    let files = match check_folder(table, &dir) {
        Ok(files) => files,
        Err(err) => return without_files(damaged(ADDON_VERSION, unreadable(&err))),
    };
    let state = match first_problem(&files) {
        Some((file, problem)) => damaged(file, problem.clone()),
        None => AddonState::Ready { dir },
    };
    Examination { state, files }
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
    install(pinned_files(), zip_bytes, state_dir, &Host::real())
}

/// [`install_from_zip`] against another table.
#[cfg(any(test, feature = "testing"))]
pub fn install_from_zip_with(
    table: &[PinnedFile],
    zip_bytes: &[u8],
    state_dir: &Path,
) -> Result<PathBuf, AddonError> {
    install(table, zip_bytes, state_dir, &Host::real())
}

/// Checks a zip as an install does, and writes nothing: that it is one, holds
/// exactly the add-on's names, is for this build, and that every file has its
/// pinned size and content. A caller that must stop something before an
/// install asks this first.
pub fn check_zip(zip_bytes: &[u8]) -> Result<(), AddonError> {
    check_entries(pinned_files(), zip_bytes)
}

/// [`check_zip`] against another table.
#[cfg(any(test, feature = "testing"))]
pub fn check_zip_with(table: &[PinnedFile], zip_bytes: &[u8]) -> Result<(), AddonError> {
    check_entries(table, zip_bytes)
}

fn check_entries(table: &[PinnedFile], zip_bytes: &[u8]) -> Result<(), AddonError> {
    let mut zip = open_zip(table, zip_bytes)?;
    for pinned in table {
        read_pinned(&mut zip, pinned, |_| Ok(()))?;
    }
    Ok(())
}

/// Whether the add-on of this version is complete and the zip holds the same
/// files. Then the zip is noted as the one the add-on came from, so that
/// [`installed_from`] knows it: the same files can come in a zip with other
/// bytes. A note that cannot be written is no error, and [`installed_from`]
/// then still names the zip before.
pub fn note_same_files(zip_bytes: &[u8], state_dir: &Path) -> bool {
    note_same(pinned_files(), zip_bytes, state_dir)
}

/// [`note_same_files`] against another table.
#[cfg(any(test, feature = "testing"))]
pub fn note_same_files_with(table: &[PinnedFile], zip_bytes: &[u8], state_dir: &Path) -> bool {
    note_same(table, zip_bytes, state_dir)
}

fn note_same(table: &[PinnedFile], zip_bytes: &[u8], state_dir: &Path) -> bool {
    let root = addon_root(state_dir);
    let is_folder = |path: &Path| matches!(Kind::of(path), Ok(Kind::Folder));
    if check_entries(table, zip_bytes).is_err() || !is_folder(&root) {
        return false;
    }
    let lock = write_fence::check_io(write_fence::fence(), &root)
        .ok()
        .and_then(|()| take_lock(&root, Duration::ZERO).ok());
    // Under the lock, so the files are the ones the note is about.
    if !matches!(examine_in(table, state_dir).state, AddonState::Ready { .. }) {
        return false;
    }
    let digest = Sha256Digest::of(zip_bytes);
    if lock.is_some() && installed_from(state_dir).as_ref() != Some(&digest) {
        // Written beside and renamed, so the note is the old or the new one.
        let staging = Staging(root.join(random_name(STAGING_PREFIX)));
        let dir = addon_dir(state_dir);
        let _ = write_installed_from(&staging.0, &digest)
            .and_then(|()| std::fs::rename(&staging.0, dir.join(INSTALLED_FROM)));
        sync_folder(&dir);
    }
    true
}

/// Writes the new file that says which zip an add-on came from.
fn write_installed_from(path: &Path, digest: &Sha256Digest) -> io::Result<()> {
    let mut file = write_new(path)?;
    file.write_all(format!("{}\n", digest.hex()).as_bytes())?;
    file.sync_all()
}

/// No add-on zip for this build is larger: every file as it is, the largest
/// manifest, and room for what a zip writes about each entry. So a reader of
/// a file somebody names can stop there.
pub fn max_zip_bytes() -> u64 {
    let files = pinned_files();
    let content: u64 = files.iter().map(|pinned| pinned.bytes).sum();
    content + MAX_MANIFEST_BYTES + 4096 * (files.len() as u64 + 2)
}

/// Removes every version of the add-on and what a run that died left behind;
/// `false` when no version was there. Anything else in the folder stays.
///
/// Windows does not delete a file that a program has loaded, nor move a
/// folder that one has open. Then this is an [`io::ErrorKind::ResourceBusy`]
/// error that names the place, and the add-on is still there as it was. When
/// a file is taken only after the folders were moved aside, the error is the
/// same, the add-on is gone, and the next call removes the rest. Every error
/// names the path it is about.
pub fn remove(state_dir: &Path) -> io::Result<bool> {
    remove_all(state_dir, &Host::real()).map_err(AddonError::into_io)
}

/// Removes the folders of other add-on versions and what a run that died
/// left behind. A folder with any other name stays, and so does the one of
/// this version. Best effort: a folder in use stays for the next time, and
/// nothing happens while another process installs or removes the add-on.
/// Returns the names of the other versions that are still there, sorted, or
/// the error when the add-on's folder cannot be listed.
///
/// It never waits for the lock, but it deletes files, so it does not belong on
/// an async thread. A daemon calls it once, after it loaded the add-on of this
/// version: until then an older Crystalline may still need the old folder.
pub fn remove_other_versions(state_dir: &Path) -> io::Result<Vec<String>> {
    remove_others(state_dir, &Host::real()).map_err(AddonError::into_io)
}

/// What the tests replace: the parts where Windows behaves in a way no other
/// system does.
struct Host<'a> {
    /// How long to wait for the lock.
    wait: Duration,
    /// Finds a file under a folder that cannot be deleted now because a
    /// program has it loaded.
    in_use: &'a dyn Fn(&Path) -> Option<PathBuf>,
    /// Moves a folder.
    rename: &'a dyn Fn(&Path, &Path) -> io::Result<()>,
}

impl Host<'static> {
    fn real() -> Self {
        Self {
            wait: LOCK_WAIT,
            in_use: &file_in_use,
            rename: &rename,
        }
    }
}

fn install(
    table: &[PinnedFile],
    zip_bytes: &[u8],
    state_dir: &Path,
    host: &Host<'_>,
) -> Result<PathBuf, AddonError> {
    // Everything that can be said without unpacking comes first.
    let mut zip = open_zip(table, zip_bytes)?;
    let dir = addon_dir(state_dir);
    let ready = || matches!(examine_in(table, state_dir).state, AddonState::Ready { .. });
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
    let _lock = take_lock(&root, host.wait)?;
    // The process that held the lock may have installed it.
    if ready() {
        return Ok(dir);
    }

    if !matches!(Kind::of(&root), Ok(Kind::Folder | Kind::Nothing)) {
        // A file or a link in place of our folder.
        delete(&root).map_err(|err| AddonError::at(&root, err))?;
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
    write_installed_from(&from, &digest).map_err(io_at(&from))?;
    // Once more from the disk: a virus scanner may have taken a file away.
    let written = check_folder(table, &staging.0).map_err(io_at(&staging.0))?;
    if let Some((file, problem)) = first_problem(&written) {
        return Err(AddonError::Io {
            path: staging.0.join(file),
            source: io::Error::other(format!("the file just written {problem}")),
        });
    }
    sync_folder(&staging.0);

    if matches!(Kind::of(&dir), Ok(Kind::Folder))
        && let Some(path) = (host.in_use)(&dir)
    {
        return Err(AddonError::InUse { path, reason: None });
    }
    put_in_place(&staging.0, &dir, host.rename).map_err(|err| AddonError::at(&dir, err))?;
    sync_folder(&root);
    Ok(dir)
}

fn remove_all(state_dir: &Path, host: &Host<'_>) -> Result<bool, AddonError> {
    let root = addon_root(state_dir);
    let at_root = |err| AddonError::at(&root, err);
    if Kind::of(&root).map_err(at_root)? == Kind::Nothing {
        return Ok(false);
    }
    write_fence::check_io(write_fence::fence(), &root).map_err(at_root)?;
    let _lock = take_lock(&root, host.wait)?;
    match Kind::of(&root).map_err(at_root)? {
        Kind::Nothing => return Ok(false),
        Kind::Folder => {}
        Kind::File | Kind::Other => {
            delete(&root).map_err(at_root)?;
            return Ok(true);
        }
    }
    let ours = || {
        let mut ours = entries(&root).map_err(at_root)?;
        ours.retain(|(name, _)| is_version_name(name) || is_leftover(name));
        Ok(ours)
    };
    let found = ours()?;
    if let Some(path) = found.iter().find_map(|(_, path)| (host.in_use)(path)) {
        return Err(AddonError::InUse { path, reason: None });
    }
    // The version folders lose their names first, so a removal that fails
    // halfway leaves files nobody looks for and no damaged add-on.
    let mut moved: Vec<(&Path, PathBuf)> = Vec::new();
    for (name, path) in &found {
        if is_leftover(name) || !matches!(Kind::of(path), Ok(Kind::Folder)) {
            continue;
        }
        let old = root.join(random_name(OLD_PREFIX));
        if let Err(err) = (host.rename)(path, &old) {
            let mut err = err;
            for (path, old) in &moved {
                if let Err(back) = (host.rename)(old, path) {
                    err = with_way_back(err, old, path, &back);
                }
            }
            return Err(AddonError::at(path, err));
        }
        moved.push((path, old));
    }
    for (_, path) in ours()? {
        delete(&path).map_err(|err| AddonError::at(&path, err))?;
    }
    // Only when it is empty now. A terminal that stands in it can keep it,
    // which harms nothing.
    let _ = std::fs::remove_dir(&root);
    Ok(found.iter().any(|(name, _)| !is_leftover(name)))
}

fn remove_others(state_dir: &Path, host: &Host<'_>) -> Result<Vec<String>, AddonError> {
    let root = addon_root(state_dir);
    // A linked root leads out of our folder.
    if Kind::of(&root).map_err(|err| AddonError::at(&root, err))? != Kind::Folder {
        return Ok(Vec::new());
    }
    // Folders and links. A plain file is no version and stays, and so does
    // the current folder in any case, because Windows folders ignore case.
    let others = || {
        let mut others = entries(&root).map_err(|err| AddonError::at(&root, err))?;
        others.retain(|(name, path)| {
            is_version_name(name)
                && !name.eq_ignore_ascii_case(ADDON_VERSION)
                && !matches!(Kind::of(path), Ok(Kind::File))
        });
        Ok(others)
    };
    if write_fence::check_io(write_fence::fence(), &root).is_ok()
        && let Ok(_lock) = take_lock(&root, Duration::ZERO)
    {
        remove_leftovers(&root);
        for (_, path) in others()? {
            if (host.in_use)(&path).is_some() {
                continue;
            }
            let old = root.join(random_name(OLD_PREFIX));
            if (host.rename)(&path, &old).is_ok() {
                let _ = delete(&old);
            }
        }
    }
    Ok(others()?.into_iter().map(|(name, _)| name).collect())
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
    let entries = match entries(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return AddonState::Absent,
        Err(err) => {
            return AddonState::Damaged {
                file: ROOT_NAME.to_string(),
                problem: unreadable(&err),
            };
        }
    };
    let found: Vec<String> = entries
        .into_iter()
        .filter(|(name, path)| is_version_name(name) && matches!(Kind::of(path), Ok(Kind::Folder)))
        .map(|(name, _)| name)
        .collect();
    if found.is_empty() {
        AddonState::Absent
    } else {
        AddonState::OtherVersion { found }
    }
}

/// The names and paths in a folder, sorted, because the order differs
/// between systems.
fn entries(dir: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut entries = std::fs::read_dir(dir)?
        .map(|entry| {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            Ok((name, entry.path()))
        })
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort();
    Ok(entries)
}

/// Checks the folder `dir` against `table`: first what does not belong
/// there, then every file of the table. A library that is not in the table
/// does not belong there, because Windows looks for the imports of a library
/// beside it. Nor does any folder or link.
fn check_folder(table: &[PinnedFile], dir: &Path) -> io::Result<Vec<FileCheck>> {
    let mut files = Vec::new();
    for (name, path) in entries(dir)? {
        if table.iter().any(|pinned| pinned.name == name) {
            continue;
        }
        let problem = match Kind::of(&path) {
            Ok(Kind::File) if !is_library(&name) => continue,
            // Gone since the folder was listed.
            Ok(Kind::Nothing) => continue,
            Ok(_) => FileProblem::Foreign,
            Err(err) => unreadable(&err),
        };
        files.push(FileCheck {
            name,
            problem: Some(problem),
        });
    }
    files.extend(table.iter().map(|pinned| FileCheck {
        name: pinned.name.to_string(),
        problem: check_file(pinned, &dir.join(pinned.name)),
    }));
    Ok(files)
}

fn first_problem(files: &[FileCheck]) -> Option<(&str, &FileProblem)> {
    files
        .iter()
        .find_map(|file| Some((file.name.as_str(), file.problem.as_ref()?)))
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
    read_pinned(zip, pinned, |piece| file.write_all(piece)).map_err(|err| match err {
        AddonError::Io { source, .. } => io_error(source),
        other => other,
    })?;
    file.sync_all().map_err(io_error)
}

/// Reads one file of the table, no more than its pinned size, and checks it.
fn read_pinned(
    zip: &mut Zip<'_>,
    pinned: &PinnedFile,
    write: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<(), AddonError> {
    match read_entry(zip, pinned.name, pinned.bytes, write)?.problem(pinned) {
        None => Ok(()),
        Some(problem) => Err(AddonError::BadFile {
            file: pinned.name.to_string(),
            problem,
        }),
    }
}

fn write_new(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// The folder or file an install writes to, removed when it ends early.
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

fn is_leftover(name: &str) -> bool {
    name.starts_with(STAGING_PREFIX) || name.starts_with(OLD_PREFIX)
}

/// Removes the dot folders of runs that died. Only under the lock.
fn remove_leftovers(root: &Path) {
    for (name, path) in entries(root).unwrap_or_default() {
        if is_leftover(&name) {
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
        return Err(match rename(&old, dir) {
            Ok(()) => err,
            Err(back) => with_way_back(err, &old, dir, &back),
        });
    }
    // What does not go now is a leftover for the next run.
    let _ = delete(&old);
    Ok(())
}

/// `err`, and that the folder `old` could not get its name `dir` back. It
/// stays an error of the same sort, so the advice of [`AddonError`] fits.
fn with_way_back(err: io::Error, old: &Path, dir: &Path, back: &io::Error) -> io::Error {
    let kind = if is_in_use(&err) {
        io::ErrorKind::ResourceBusy
    } else {
        err.kind()
    };
    io::Error::new(
        kind,
        format!(
            "{err}; and {} could not get its name {} back: {back}",
            old.display(),
            dir.display()
        ),
    )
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

/// Whether the system refused because a program uses the file. On Windows
/// that is `ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`,
/// `ERROR_LOCK_VIOLATION` or `ERROR_USER_MAPPED_FILE`.
fn is_in_use(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::ResourceBusy
        || (cfg!(windows) && matches!(err.raw_os_error(), Some(5 | 32 | 33 | 1224)))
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
            lasts(|| {
                // Not 5: a file marked read-only gives that and can be
                // replaced.
                OpenOptions::new()
                    .write(true)
                    .open(path)
                    .is_err_and(|err| matches!(err.raw_os_error(), Some(32 | 33 | 1224)))
            })
        })
}

/// Whether `busy` still holds after a few tries. A virus scanner has a file
/// open for a moment, a program that loaded it keeps it.
fn lasts(mut busy: impl FnMut() -> bool) -> bool {
    for _ in 0..5 {
        if !busy() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    busy()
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

/// Takes the lock beside `root`. The file stays when the lock is dropped:
/// deleting it would let two processes hold two different locks.
fn take_lock(root: &Path, wait: Duration) -> Result<File, AddonError> {
    let path = root.with_file_name(LOCK_FILE);
    match lock_file(&path, wait) {
        Ok(Some(lock)) => Ok(lock),
        Ok(None) => Err(AddonError::Busy),
        Err(source) => Err(AddonError::Io { path, source }),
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

    /// The real parts, waiting only a moment for the lock.
    fn hasty() -> Host<'static> {
        Host {
            wait: Duration::from_millis(1),
            ..Host::real()
        }
    }

    /// A state folder with the small add-on in it.
    fn installed() -> tempfile::TempDir {
        let state = tempfile::tempdir().unwrap();
        install_from_zip_with(&small_table(), &small_zip(), state.path()).unwrap();
        state
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = entries(dir)
            .unwrap()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_largest_zip_is_the_sum_of_its_parts() {
        let content: u64 = pinned_files().iter().map(|pinned| pinned.bytes).sum();
        let most = max_zip_bytes();
        assert!(most > content + MAX_MANIFEST_BYTES, "{most}");
        assert!(most < content + 1024 * 1024, "{most}");
    }

    #[test]
    fn a_zip_is_checked_before_anything_is_unpacked() {
        let err = check_zip(b"no zip").unwrap_err();
        assert!(matches!(err, AddonError::BadZip(_)), "{err}");
        // The real table has more files than the small zip.
        let err = check_zip(&small_zip()).unwrap_err();
        assert!(matches!(err, AddonError::BadFile { .. }), "{err}");
    }

    #[test]
    fn nothing_changes_while_another_process_holds_the_lock() {
        let state = installed();
        let root = addon_root(state.path());
        let dll = addon_dir(state.path()).join("onnxruntime.dll");
        std::fs::write(&dll, "damaged").unwrap();
        // The other process is in the middle of its install.
        std::fs::create_dir(root.join(".staging-theirs")).unwrap();
        std::fs::create_dir(root.join("ort1.0.0-webgpu0.1.0")).unwrap();
        let before = names(&root);
        let lock = take_lock(&root, Duration::ZERO).unwrap();

        let err = install(&small_table(), &small_zip(), state.path(), &hasty()).unwrap_err();
        assert!(matches!(err, AddonError::Busy), "{err}");
        let err = remove_all(state.path(), &hasty()).unwrap_err().into_io();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(
            remove_other_versions(state.path()).unwrap(),
            ["ort1.0.0-webgpu0.1.0"]
        );
        assert_eq!(names(&root), before);
        assert_eq!(std::fs::read(&dll).unwrap(), b"damaged");

        drop(lock);
        assert!(remove_other_versions(state.path()).unwrap().is_empty());
        assert_eq!(names(&root), [ADDON_VERSION]);
    }

    #[test]
    fn a_loaded_file_stops_an_install_and_a_removal_before_they_change_anything() {
        let state = installed();
        let root = addon_root(state.path());
        let dll = addon_dir(state.path()).join("onnxruntime.dll");
        std::fs::write(&dll, "damaged").unwrap();
        std::fs::create_dir(root.join("ort1.0.0-webgpu0.1.0")).unwrap();
        let before = names(&root);
        let loaded = Host {
            in_use: &|_| Some(dll.clone()),
            ..hasty()
        };

        let err = install(&small_table(), &small_zip(), state.path(), &loaded).unwrap_err();
        assert!(
            matches!(&err, AddonError::InUse { path, .. } if *path == dll),
            "{err}"
        );
        let err = remove_all(state.path(), &loaded).unwrap_err().into_io();
        assert_eq!(err.kind(), io::ErrorKind::ResourceBusy);
        assert!(err.to_string().contains("onnxruntime.dll"), "{err}");
        assert_eq!(
            remove_others(state.path(), &loaded).unwrap(),
            ["ort1.0.0-webgpu0.1.0"]
        );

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
        let err = put_in_place(&staging, &dir, &refuses).unwrap_err();
        assert_eq!(err.to_string(), "refused");
        assert_eq!(names(root.path()), ["new", "version"]);
        assert_eq!(std::fs::read(dir.join("file")).unwrap(), b"old");

        put_in_place(&staging, &dir, &rename).unwrap();
        assert_eq!(names(root.path()), ["version"]);
        assert_eq!(std::fs::read(dir.join("file")).unwrap(), b"new");
    }

    /// The way back can fail too, and then a person must know where the old
    /// folder is.
    #[test]
    fn a_way_back_that_fails_is_reported_beside_the_first_error() {
        for (kind, in_use) in [
            (io::ErrorKind::ResourceBusy, true),
            (io::ErrorKind::PermissionDenied, false),
        ] {
            let state = installed();
            let root = addon_root(state.path());
            std::fs::write(addon_dir(state.path()).join("onnxruntime.dll"), "damaged").unwrap();
            // The new folder cannot take its place, nor the old one its own.
            let stuck = |from: &Path, to: &Path| {
                let name = from.file_name().unwrap().to_string_lossy();
                if name.starts_with(STAGING_PREFIX) {
                    return Err(io::Error::new(kind, "the first error"));
                }
                if name.starts_with(OLD_PREFIX) {
                    return Err(io::Error::other("no way back"));
                }
                std::fs::rename(from, to)
            };
            let host = Host {
                rename: &stuck,
                ..hasty()
            };
            let installing = install(&small_table(), &small_zip(), state.path(), &host)
                .unwrap_err()
                .into_io();

            // The first of two folders moves, the second does not.
            for name in ["ort1.0.0-webgpu0.1.0", "ort1.1.0-webgpu0.1.0"] {
                std::fs::create_dir(root.join(name)).unwrap();
            }
            let moved = std::cell::Cell::new(false);
            let stuck = |from: &Path, to: &Path| {
                let name = from.file_name().unwrap().to_string_lossy();
                if name.starts_with(OLD_PREFIX) {
                    return Err(io::Error::other("no way back"));
                }
                if moved.replace(true) {
                    return Err(io::Error::new(kind, "the first error"));
                }
                std::fs::rename(from, to)
            };
            let host = Host {
                rename: &stuck,
                ..hasty()
            };
            let removing = remove_all(state.path(), &host).unwrap_err().into_io();
            for err in [removing, installing] {
                assert_eq!(err.kind(), kind, "{err}");
                let said = err.to_string();
                assert!(said.contains("the first error"), "{said}");
                assert!(said.contains("no way back"), "{said}");
                assert!(said.contains(OLD_PREFIX), "{said}");
                assert_eq!(said.contains("stop Crystalline"), in_use, "{said}");
            }
        }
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

    /// A folder that a terminal stands in shows itself only when it is moved.
    #[test]
    fn a_folder_that_cannot_be_moved_stops_an_install_and_a_removal() {
        for (kind, in_use) in [
            (io::ErrorKind::ResourceBusy, true),
            (io::ErrorKind::PermissionDenied, false),
        ] {
            let state = installed();
            let root = addon_root(state.path());
            std::fs::write(addon_dir(state.path()).join("onnxruntime.dll"), "damaged").unwrap();
            std::fs::create_dir(root.join("ort1.0.0-webgpu0.1.0")).unwrap();
            let before = names(&root);
            let stuck = |from: &Path, to: &Path| {
                if from.ends_with(ADDON_VERSION) {
                    return Err(io::Error::new(kind, "the system's words"));
                }
                std::fs::rename(from, to)
            };
            let host = Host {
                rename: &stuck,
                ..hasty()
            };

            let installing = install(&small_table(), &small_zip(), state.path(), &host)
                .unwrap_err()
                .into_io();
            assert_eq!(names(&root), before);
            let removing = remove_all(state.path(), &host).unwrap_err().into_io();
            // The folder that did move has its name back.
            assert_eq!(names(&root), before);
            for err in [installing, removing] {
                assert_eq!(err.kind(), kind, "{err}");
                let said = err.to_string();
                assert!(said.contains(ADDON_VERSION), "{said}");
                assert!(said.contains("the system's words"), "{said}");
                assert_eq!(said.contains("stop Crystalline"), in_use, "{said}");
            }
        }
    }

    #[test]
    fn a_file_that_is_busy_for_a_moment_is_not_in_use() {
        let mut tries = 0;
        assert!(!lasts(|| {
            tries += 1;
            tries < 3
        }));
        assert_eq!(tries, 3);
        assert!(lasts(|| true));
    }

    /// Only the limit stops the unpacking. What was written until then lies
    /// in the folder.
    #[test]
    fn a_zip_bomb_is_unpacked_to_one_byte_over_the_pinned_size() {
        let bomb = vec![0_u8; 4 << 20];
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        zip.start_file("onnxruntime.dll", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&bomb).unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let staging = tempfile::tempdir().unwrap();
        let mut zip = zip::ZipArchive::new(io::Cursor::new(bytes.as_slice())).unwrap();
        let pinned = &small_table()[0];
        let err = unpack(&mut zip, pinned, staging.path()).unwrap_err();
        assert!(
            matches!(
                err,
                AddonError::BadFile {
                    problem: FileProblem::WrongSize,
                    ..
                }
            ),
            "{err}"
        );
        let written = std::fs::metadata(staging.path().join("onnxruntime.dll")).unwrap();
        assert_eq!(written.len(), pinned.bytes + 1);
    }

    #[test]
    fn a_version_folder_is_known_by_its_name() {
        for ours in [
            ADDON_VERSION,
            "ort1.0.0-webgpu0.1.0",
            "ORT1.33.0-WebGPU0.7.0-rc.1",
            "ort1.33.0-dev.20270101-webgpu0.7.0",
        ] {
            assert!(is_version_name(ours), "{ours}");
        }
        for other in [
            "",
            "ort",
            "older",
            "ort1.0.0",
            "ort1.0.0-webgpu",
            "ort-webgpu0.1.0",
            "orthography-webgpu-notes",
            ".old-ort1.0.0-webgpu0.1.0",
            "my ort1.0.0-webgpu0.1.0",
            "ort1.0.0-webgpu0.1.0 copy",
            "ort1.32.0-webgpu0.6.0-backup",
            "ort1.32.0-webgpu0.6.0.old",
            "ort1.32.0-webgpu0.6.0-copy.2",
            "ort1.32.0-webgpu0.6.0-rc",
            "ort1..0-webgpu0.6.0",
        ] {
            assert!(!is_version_name(other), "{other}");
        }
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

    /// A running `cmd.exe`, ended when this drops, so also when a test fails.
    #[cfg(windows)]
    struct Terminal {
        child: std::process::Child,
        /// Kept open, because the terminal goes on writing its prompt.
        output: io::BufReader<std::process::ChildStdout>,
    }

    #[cfg(windows)]
    impl Terminal {
        /// Starts `program` in the folder `dir` and waits until it has
        /// written a line: only then it surely stands in the folder.
        fn start(program: &Path, dir: &Path) -> Self {
            use std::process::Stdio;
            let mut child = std::process::Command::new(program)
                .args(["/d", "/k", "echo", "ready"])
                .current_dir(dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let output = io::BufReader::new(child.stdout.take().unwrap());
            let mut terminal = Self { child, output };
            let mut line = String::new();
            io::BufRead::read_line(&mut terminal.output, &mut line).unwrap();
            assert_eq!(line.trim_end(), "ready");
            terminal
        }
    }

    #[cfg(windows)]
    impl Drop for Terminal {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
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
        let running = Terminal::start(&program, state.path());
        let before = names(&dir);

        assert_eq!(file_in_use(&dir), Some(program.clone()));
        let refused = install_from_zip_with(&small_table(), &small_zip(), state.path());
        let not_removed = remove(state.path());
        let after = names(&dir);
        drop(running);

        assert!(
            matches!(refused, Err(AddonError::InUse { .. })),
            "{refused:?}"
        );
        assert_eq!(not_removed.unwrap_err().kind(), io::ErrorKind::ResourceBusy);
        assert_eq!(after, before);
        assert!(remove(state.path()).unwrap());
        assert!(!addon_root(state.path()).exists());
    }

    /// The folder a terminal stands in cannot be moved, though none of its
    /// files is in use.
    #[cfg(windows)]
    #[test]
    fn a_folder_with_a_terminal_in_it_is_in_use() {
        let state = installed();
        let dir = addon_dir(state.path());
        let terminal = Terminal::start(Path::new("cmd"), &dir);
        let refused = remove(state.path());
        let after = inspect_with(&small_table(), state.path());
        drop(terminal);

        let err = refused.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ResourceBusy, "{err}");
        assert!(err.to_string().contains(ADDON_VERSION), "{err}");
        assert_eq!(after, AddonState::Ready { dir });
        assert!(remove(state.path()).unwrap());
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
        junction(&addon_root(state.path()).join("ort1.0.0-webgpu0.1.0"));
        remove_other_versions(state.path()).unwrap();
        assert_eq!(names(&addon_root(state.path())), [ADDON_VERSION]);
        assert!(remove(state.path()).unwrap());

        std::fs::create_dir_all(addon_root(state.path()).parent().unwrap()).unwrap();
        junction(&addon_root(state.path()));
        assert!(remove(state.path()).unwrap());
        assert_eq!(names(outside.path()), ["keep"]);
    }
}
