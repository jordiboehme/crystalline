//! The Windows calls behind [`guard`](super::guard) and
//! [`proof`](super::proof): each one reads a fact or sets a mode of this
//! process or thread, and decides nothing. A call that fails gives the answer
//! that ends on the CPU.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND,
    DXGI_MEMORY_SEGMENT_GROUP, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter1,
    IDXGIAdapter3, IDXGIFactory1,
};
use windows::core::{GUID, HRESULT, Interface};
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, HMODULE, WIN32_ERROR,
};
use windows_sys::Win32::Globalization::{
    CP_UTF8, GetACP, WC_ERR_INVALID_CHARS, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, GetShortPathNameW, VS_FIXEDFILEINFO,
    VerQueryValueW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    GetThreadErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetThreadErrorMode,
    THREAD_ERROR_MODE,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32,
    LOAD_LIBRARY_SEARCH_USER_DIRS, LoadLibraryExW, SetDefaultDllDirectories,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_64KEY, REG_DWORD, REG_SZ, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use super::guard::{
    DEVELOPER_MODE_POLICY_KEY, DEVELOPER_MODE_SETTINGS_KEY, DEVELOPER_MODE_VALUE, DeveloperMode,
    KeyRead, VcFile, VcVersion,
};
use super::proof::AdapterUse;

/// The registry key where Microsoft's installer notes the Visual C++ runtime.
const VC_RUNTIME_KEY: &str = r"SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64";

/// GB18030, the one code page beside UTF-8 that takes no options in
/// `WideCharToMultiByte`.
const CP_GB18030: u32 = 54936;

/// Text for a Windows call: UTF-16 with a zero at the end. `None` for a text
/// with a zero inside, which Windows would cut there.
fn wide(text: impl AsRef<std::ffi::OsStr>) -> Option<Vec<u16>> {
    let mut wide: Vec<u16> = text.as_ref().encode_wide().collect();
    if wide.contains(&0) {
        return None;
    }
    wide.push(0);
    Some(wide)
}

/// The text from a call that writes into a buffer and returns the length it
/// wrote, or the size it needs when the buffer is too small, or 0 for an
/// error.
fn filled(call: impl Fn(&mut [u16]) -> u32) -> Option<OsString> {
    let mut buffer = vec![0u16; 512];
    for _ in 0..3 {
        let length = call(&mut buffer) as usize;
        if length == 0 {
            return None;
        }
        if length < buffer.len() {
            return Some(OsString::from_wide(&buffer[..length]));
        }
        buffer.resize(length + 1, 0);
    }
    None
}

/// Whether Developer Mode is on, read now.
pub fn read_developer_mode() -> DeveloperMode {
    super::guard::developer_mode(
        read_dword(DEVELOPER_MODE_POLICY_KEY, DEVELOPER_MODE_VALUE),
        read_dword(DEVELOPER_MODE_SETTINGS_KEY, DEVELOPER_MODE_VALUE),
    )
}

/// A file of the Visual C++ runtime, by the version in the file itself.
///
/// The add-on gets the one in the system directory, unless a DLL of this name
/// is loaded already: Windows then takes that one, wherever it came from.
pub fn vc_file(name: &str) -> VcFile {
    let path = match loaded_from(name) {
        Loaded::No => system_directory().map(|dir| dir.join(name)),
        Loaded::From(path) => Some(path),
        Loaded::Somewhere => None,
    };
    match path {
        Some(path) if !path.is_file() => VcFile::Missing,
        Some(path) => file_version(&path).map_or(VcFile::Unreadable, VcFile::Version),
        None => VcFile::Unreadable,
    }
}

/// Whether and from where a DLL is loaded in this process.
enum Loaded {
    No,
    From(PathBuf),
    /// Loaded, and Windows does not say from where.
    Somewhere,
}

fn loaded_from(name: &str) -> Loaded {
    let Some(name) = wide(name) else {
        return Loaded::No;
    };
    // SAFETY: `name` ends with a zero and outlives the call.
    let module = unsafe { GetModuleHandleW(name.as_ptr()) };
    if module.is_null() {
        return Loaded::No;
    }
    // The longest path Windows knows. The call cuts a longer one and then
    // returns the length of the buffer.
    let mut buffer = vec![0u16; 1 << 15];
    // SAFETY: the pointer and the length describe the buffer. If the DLL was
    // unloaded since, the call finds no such handle and returns 0.
    let length = unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) };
    match length as usize {
        length if length > 0 && length < buffer.len() => {
            Loaded::From(OsString::from_wide(&buffer[..length]).into())
        }
        _ => Loaded::Somewhere,
    }
}

/// The first two numbers of the version in a file.
fn file_version(path: &Path) -> Option<VcVersion> {
    let path = wide(path)?;
    // SAFETY: `path` ends with a zero, and no second answer is asked for.
    let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), null_mut()) };
    if size == 0 {
        return None;
    }
    // Numbers of four bytes, because the block holds some and is read as such.
    let mut block = vec![0u32; (size as usize).div_ceil(4)];
    // SAFETY: `path` ends with a zero, and `block` has at least `size` bytes.
    let read = unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, block.as_mut_ptr().cast()) };
    if read == 0 {
        return None;
    }
    let root = wide("\\")?;
    let mut info: *mut core::ffi::c_void = null_mut();
    let mut length = 0;
    // SAFETY: `block` was filled by the call above, `root` ends with a zero,
    // and the two answers have valid places.
    let found =
        unsafe { VerQueryValueW(block.as_ptr().cast(), root.as_ptr(), &mut info, &mut length) };
    if found == 0 || info.is_null() || (length as usize) < size_of::<VS_FIXEDFILEINFO>() {
        return None;
    }
    // SAFETY: `info` points into `block`, which is still there, to `length`
    // bytes, which are enough. The type is made of plain numbers, and the
    // read asks for no alignment.
    let info = unsafe { info.cast::<VS_FIXEDFILEINFO>().read_unaligned() };
    // The mark every such block starts with.
    if info.dwSignature != 0xFEEF_04BD {
        return None;
    }
    let version = info.dwFileVersionMS;
    Some(VcVersion((version >> 16) as u16, version as u16))
}

/// Makes Windows look for a DLL that is loaded without a path in its system
/// directory, and in folders that code in this process added to the search:
/// no longer in the program's folder, the Windows folder, the current folder
/// or PATH. It holds for the whole process and cannot be taken back.
///
/// A graphics driver may add a folder of its own (`AddDllDirectory`) and then
/// load from it by plain name, so the added folders stay in.
/// `LOAD_LIBRARY_SEARCH_DEFAULT_DIRS` would have them too, but it brings the
/// program's folder back, and an old `MSVCP140.dll` there would win over the
/// one in the system directory that was checked.
///
/// The shader compiler of the add-on asks for a `dxil.dll` like that when it
/// is loaded, and the add-on has none. Without this, one that lies in the
/// folder where Crystalline was started would run in this process.
///
/// The loads that must still work name their folder: the add-on's DLLs are
/// loaded by full path, and what they import is in the system directory.
/// Programs that this process starts do not inherit the setting.
pub fn only_system_dlls() -> bool {
    // SAFETY: takes a number and changes only where later loads look.
    unsafe {
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_USER_DIRS) != 0
    }
}

fn system_directory() -> Option<PathBuf> {
    // SAFETY: the pointer and the length describe the buffer, which outlives
    // the call.
    filled(|buffer| unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) })
        .map(PathBuf::from)
}

/// The version of the installed Visual C++ runtime, for display.
pub fn vc_runtime_version() -> Option<String> {
    let key = Key::open(VC_RUNTIME_KEY).ok()?;
    let mut data = [0u8; 256];
    let (kind, length) = key.query("Version", &mut data).ok()?;
    if kind != REG_SZ {
        return None;
    }
    let text: Vec<u16> = data[..length.min(data.len())]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    Some(String::from_utf16_lossy(&text[..end])).filter(|text| !text.is_empty())
}

/// A key of `HKEY_LOCAL_MACHINE`, opened for reading in the 64-bit view.
struct Key(HKEY);

impl Key {
    fn open(path: &str) -> Result<Key, WIN32_ERROR> {
        let path = wide(path).ok_or(ERROR_PATH_NOT_FOUND)?;
        let mut key: HKEY = null_mut();
        // SAFETY: `path` ends with a zero and `key` is a valid place for the
        // answer; both outlive the call.
        let code = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                path.as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_WOW64_64KEY,
                &mut key,
            )
        };
        if code == ERROR_SUCCESS {
            Ok(Key(key))
        } else {
            Err(code)
        }
    }

    /// Reads the bytes of a value into `data`: its type and its length. A
    /// value that is longer than `data` is an error.
    fn query(&self, name: &str, data: &mut [u8]) -> Result<(u32, usize), WIN32_ERROR> {
        let name = wide(name).ok_or(ERROR_PATH_NOT_FOUND)?;
        let mut kind = 0;
        let mut length = data.len() as u32;
        // SAFETY: the key is open until `self` is dropped, `name` ends with a
        // zero, and `length` holds the size of `data`, so nothing is written
        // past its end.
        let code = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                null(),
                &mut kind,
                data.as_mut_ptr(),
                &mut length,
            )
        };
        if code == ERROR_SUCCESS {
            Ok((kind, length as usize))
        } else {
            Err(code)
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key was opened by `open` and is closed only here.
        unsafe { RegCloseKey(self.0) };
    }
}

fn read_dword(path: &str, value: &str) -> KeyRead {
    let key = match Key::open(path) {
        Ok(key) => key,
        Err(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => return KeyRead::NoKey,
        Err(_) => return KeyRead::Unreadable,
    };
    let mut number = [0u8; 4];
    match key.query(value, &mut number) {
        Ok((REG_DWORD, 4)) => KeyRead::Dword(u32::from_le_bytes(number)),
        Err(ERROR_FILE_NOT_FOUND) => KeyRead::NoValue,
        _ => KeyRead::Unreadable,
    }
}

/// Whether a path can be written in the code page of Windows without losing
/// a letter. The plug-in's own library does the same conversion.
pub fn fits_code_page(path: &Path) -> bool {
    let text: Vec<u16> = path.as_os_str().encode_wide().collect();
    // No code page takes more than four bytes for one UTF-16 unit.
    let (Ok(length), Ok(size)) = (i32::try_from(text.len()), i32::try_from(text.len() * 4)) else {
        return false;
    };
    let mut bytes = vec![0u8; text.len() * 4];
    let mut replaced = 0;
    // SAFETY: takes nothing and only returns a number.
    let page = unsafe { GetACP() };
    // These two refuse the other flag and the question about replaced
    // letters, and need neither: they have every letter.
    let whole_unicode = matches!(page, CP_UTF8 | CP_GB18030);
    // SAFETY: both pointers come with the length of what they point to, and
    // `replaced` is a valid place for the answer or not passed.
    let written = unsafe {
        WideCharToMultiByte(
            page,
            if whole_unicode {
                WC_ERR_INVALID_CHARS
            } else {
                WC_NO_BEST_FIT_CHARS
            },
            text.as_ptr(),
            length,
            bytes.as_mut_ptr(),
            size,
            null(),
            if whole_unicode {
                null_mut()
            } else {
                &mut replaced
            },
        )
    };
    written > 0 && replaced == 0
}

/// The short (8.3) path of a folder that exists. On a drive without short
/// names Windows answers with the long one.
pub fn short_path(path: &Path) -> Option<PathBuf> {
    let path = wide(path)?;
    // SAFETY: `path` ends with a zero, and the pointer and the length
    // describe the buffer; both outlive the call.
    filled(|buffer| unsafe {
        GetShortPathNameW(path.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32)
    })
    .map(PathBuf::from)
}

/// Runs `f` with the dialogs off that Windows opens when a DLL cannot be
/// loaded, on this thread only. Without this a damaged plug-in opens a "Bad
/// Image" dialog that nobody sees in a daemon, and the load waits for it
/// forever. The old mode comes back when `f` returns or panics.
pub fn with_no_error_dialogs<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(THREAD_ERROR_MODE);
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: only sets the mode of this thread; no old mode is
            // asked for.
            unsafe { SetThreadErrorMode(self.0, null_mut()) };
        }
    }
    // SAFETY: takes nothing and only returns the mode of this thread.
    let old = unsafe { GetThreadErrorMode() };
    // What was off stays off.
    let quiet = old | SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX;
    // SAFETY: only sets the mode of this thread; the old one is known. It
    // fails only for a mode that does not exist.
    unsafe { SetThreadErrorMode(quiet, null_mut()) };
    let _restore = Restore(old);
    f()
}

/// Turns the error dialogs on for this process, the way a program is started
/// from the desktop. A test runner starts its programs with them off.
#[cfg(any(test, feature = "testing"))]
pub fn allow_error_dialogs() {
    use windows_sys::Win32::System::Diagnostics::Debug::SetErrorMode;
    // SAFETY: only sets the mode of this process.
    unsafe { SetErrorMode(0) };
}

/// Whether a DLL of this name is loaded in this process.
#[cfg(any(test, feature = "testing"))]
pub fn is_loaded(name: &str) -> bool {
    !matches!(loaded_from(name), Loaded::No)
}

/// The file of a DLL that is loaded in this process.
#[cfg(any(test, feature = "testing"))]
pub fn loaded_path(name: &str) -> Option<PathBuf> {
    match loaded_from(name) {
        Loaded::From(path) => Some(path),
        Loaded::No | Loaded::Somewhere => None,
    }
}

/// Sets a variable of this process, for the DLLs that are loaded later.
#[cfg(any(test, feature = "testing"))]
pub fn set_variable(name: &str, value: &str) {
    // SAFETY: on Windows the environment may be changed at any time.
    unsafe { std::env::set_var(name, value) };
}

/// Loads a DLL by its plain name, the way the shader compiler asks for
/// `dxil.dll`, and says whether Windows found one. The DLL is let go again,
/// so its file can be deleted.
#[cfg(any(test, feature = "testing"))]
pub fn load_by_name(name: &str) -> bool {
    use windows_sys::Win32::Foundation::FreeLibrary;
    let Some(library) = load_library(name.as_ref(), 0) else {
        return false;
    };
    // SAFETY: the load above gave this handle, and nothing keeps anything
    // from the DLL.
    unsafe { FreeLibrary(library) };
    true
}

/// Adds a folder to the search for DLLs, the way a graphics driver may.
#[cfg(any(test, feature = "testing"))]
pub fn add_library_folder(folder: &Path) -> bool {
    use windows_sys::Win32::System::LibraryLoader::AddDllDirectory;
    let folder = wide(folder).expect("a path without a zero");
    // SAFETY: `folder` ends with a zero and outlives the call.
    !unsafe { AddDllDirectory(folder.as_ptr()) }.is_null()
}

/// Loads a DLL by its full path, the way the graphics plug-in loads the
/// shader compiler.
#[cfg(any(test, feature = "testing"))]
pub fn load_like_the_plugin(path: &Path) -> bool {
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    };
    load_library(
        path,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
    )
    .is_some()
}

fn load_library(path: &Path, flags: u32) -> Option<HMODULE> {
    let path = wide(path)?;
    // SAFETY: `path` ends with a zero. The callers name only DLLs of Windows
    // and, in tests, copies of them and DLLs of the add-on.
    let library = unsafe { LoadLibraryExW(path.as_ptr(), null_mut(), flags) };
    (!library.is_null()).then_some(library)
}

/// `CreateDXGIFactory2` of `dxgi.dll`.
type CreateFactory =
    unsafe extern "system" fn(u32, *const GUID, *mut *mut core::ffi::c_void) -> HRESULT;

/// `D3D12CreateDevice` of `d3d12.dll`.
type CreateDevice = unsafe extern "system" fn(
    *mut core::ffi::c_void,
    i32,
    *const GUID,
    *mut *mut core::ffi::c_void,
) -> HRESULT;

/// The address of a function in a DLL of the system directory. The DLL stays
/// loaded.
///
/// Our program does not import these two DLLs: it would then not start on a
/// Windows without them, for example in a container.
fn system_function(dll: &str, name: &core::ffi::CStr) -> Result<*const (), String> {
    let missing = || format!("Windows has no {} in {dll}", name.to_string_lossy());
    let library = load_library(dll.as_ref(), LOAD_LIBRARY_SEARCH_SYSTEM32).ok_or_else(missing)?;
    // SAFETY: the DLL is loaded and `name` ends with a zero.
    let function = unsafe { GetProcAddress(library, name.as_ptr().cast()) };
    function.map(|f| f as *const ()).ok_or_else(missing)
}

fn failed(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |error| format!("{what} failed with {}", error.code())
}

/// Every graphics card Windows lists now, with its description. A new list
/// each time, because a list that was made does not change.
fn adapters() -> Result<Vec<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)>, String> {
    let create = system_function("dxgi.dll", c"CreateDXGIFactory2")?;
    // SAFETY: this is the type of `CreateDXGIFactory2` in Microsoft's
    // description.
    let create: CreateFactory = unsafe { std::mem::transmute(create) };
    let mut factory = null_mut();
    // SAFETY: the id belongs to the interface that is read below, and
    // `factory` is a valid place for the answer.
    unsafe { create(0, &IDXGIFactory1::IID, &mut factory) }
        .ok()
        .map_err(failed("CreateDXGIFactory2"))?;
    if factory.is_null() {
        return Err("CreateDXGIFactory2 gave nothing".to_string());
    }
    // SAFETY: the call above went well, so this is a factory with one
    // reference that is ours.
    let factory = unsafe { IDXGIFactory1::from_raw(factory) };
    let mut found = Vec::new();
    for index in 0.. {
        // SAFETY: a call on a live factory that takes a number.
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(end) if end.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => return Err(failed("EnumAdapters1")(error)),
        };
        // SAFETY: a call on a live adapter that only returns numbers.
        let about = unsafe { adapter.GetDesc1() }.map_err(failed("GetDesc1"))?;
        found.push((adapter, about));
    }
    Ok(found)
}

/// The number of a card the way ONNX Runtime writes it.
fn luid(about: &DXGI_ADAPTER_DESC1) -> u64 {
    let luid = about.AdapterLuid;
    ((luid.HighPart as u64) << 32) | u64::from(luid.LowPart)
}

/// The most memory of its own that a card has, in megabytes, and 0 when
/// Windows lists none but the software one.
pub fn largest_card_memory_mb() -> Result<u64, String> {
    let own = adapters()?
        .into_iter()
        .filter(|(_, about)| about.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
        .map(|(_, about)| about.DedicatedVideoMemory as u64 >> 20);
    Ok(own.max().unwrap_or(0))
}

/// How much memory of every card this process uses now. An error when Windows
/// does not say it for each one.
pub fn adapter_use() -> Result<Vec<AdapterUse>, String> {
    let read = |(adapter, about): (IDXGIAdapter1, DXGI_ADAPTER_DESC1)| {
        let text = &about.Description;
        let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
        let name = String::from_utf16_lossy(&text[..end]).trim().to_string();
        let on_this = |error| format!("{} for {name}", failed("QueryVideoMemoryInfo")(error));
        let adapter: IDXGIAdapter3 = adapter.cast().map_err(on_this)?;
        let used = |group: DXGI_MEMORY_SEGMENT_GROUP| {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            // SAFETY: a call on a live adapter, and `info` is a valid place
            // for the answer. A card alone is node 0.
            unsafe { adapter.QueryVideoMemoryInfo(0, group, &mut info) }.map_err(on_this)?;
            Ok::<u64, String>(info.CurrentUsage)
        };
        Ok(AdapterUse {
            luid: luid(&about),
            software: about.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
            local: used(DXGI_MEMORY_SEGMENT_GROUP_LOCAL)?,
            non_local: used(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL)?,
            name,
        })
    };
    adapters()?.into_iter().map(read).collect()
}

/// Whether Direct3D 12 would open the card with this number, with the feature
/// level that the plug-in asks for. Nothing is opened. It says nothing about
/// what the plug-in wants beyond that.
pub fn card_opens(card: u64) -> Result<(), String> {
    let (adapter, _) = adapters()?
        .into_iter()
        .find(|(_, about)| luid(about) == card)
        .ok_or("Windows does not list it any more")?;
    let create = system_function("d3d12.dll", c"D3D12CreateDevice")?;
    // SAFETY: this is the type of `D3D12CreateDevice` in Microsoft's
    // description.
    let create: CreateDevice = unsafe { std::mem::transmute(create) };
    // SAFETY: the adapter lives until the call returned, and without a place
    // for the device the call only tests whether it could make one.
    unsafe {
        create(
            adapter.as_raw(),
            D3D_FEATURE_LEVEL_11_0.0,
            &ID3D12Device::IID,
            null_mut(),
        )
    }
    // `S_FALSE` is the good answer here, and `ok` takes it as good.
    .ok()
    .map_err(failed("D3D12CreateDevice"))
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Diagnostics::Debug::SEM_NOGPFAULTERRORBOX;

    use super::*;

    const WINDOWS: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

    #[test]
    fn a_registry_number_is_read_and_everything_else_is_told_apart() {
        assert!(matches!(
            read_dword(WINDOWS, "CurrentMajorVersionNumber"),
            KeyRead::Dword(10..)
        ));
        assert_eq!(read_dword(WINDOWS, "NoSuchValue"), KeyRead::NoValue);
        // A text where a number belongs.
        assert_eq!(read_dword(WINDOWS, "ProductName"), KeyRead::Unreadable);
        assert_eq!(
            read_dword(r"SOFTWARE\NoSuchVendor\NoSuchProgram", "Value"),
            KeyRead::NoKey
        );
    }

    #[test]
    fn a_vc_file_is_told_by_the_version_in_the_file() {
        // Loaded in every process, and with the version of Windows.
        let VcFile::Version(VcVersion(major, _)) = vc_file("kernel32.dll") else {
            panic!("{:?}", vc_file("kernel32.dll"))
        };
        assert!(major >= 6, "{major}");
        assert_eq!(vc_file("no-such-file.dll"), VcFile::Missing);
        // A text file in the system directory, which has no version.
        assert_eq!(vc_file(r"drivers\etc\hosts"), VcFile::Unreadable);
    }

    #[test]
    fn a_file_has_a_version_only_with_a_readable_block() {
        let kernel = system_directory().unwrap().join("kernel32.dll");
        assert!(file_version(&kernel).is_some());
        let dir = tempfile::tempdir().unwrap();
        let cut = dir.path().join("cut.dll");
        std::fs::write(&cut, &std::fs::read(&kernel).unwrap()[..4096]).unwrap();
        assert_eq!(file_version(&cut), None);
        assert_eq!(file_version(&dir.path().join("nothing.dll")), None);
    }

    #[test]
    fn a_path_fits_the_code_page_unless_a_letter_is_missing() {
        assert!(fits_code_page(Path::new(r"C:\with space\addons")));
        // SAFETY: takes nothing and only returns a number.
        let page = unsafe { GetACP() };
        let foreign = fits_code_page(Path::new("C:\\\u{6e2c}\u{8a66}"));
        match page {
            1252 => assert!(!foreign),
            CP_UTF8 => assert!(foreign),
            _ => {}
        }
        // Half of a letter fits no code page.
        assert!(!fits_code_page(Path::new(&OsString::from_wide(&[0xd800]))));
    }

    /// A machine without a real card still lists the software one.
    #[test]
    fn every_card_is_listed_once_with_its_use() {
        let found = adapter_use().unwrap();
        println!("{found:?}, {:?} MB", largest_card_memory_mb());
        assert!(largest_card_memory_mb().is_ok());
        assert!(!found.is_empty());
        for (at, card) in found.iter().enumerate() {
            assert!(!card.name.is_empty(), "{card:?}");
            assert!(found[..at].iter().all(|other| other.luid != card.luid));
            println!("{}: {:?}", card.name, card_opens(card.luid));
        }
        assert!(found.iter().any(|card| card_opens(card.luid).is_ok()));
        assert_eq!(
            card_opens(u64::MAX).unwrap_err(),
            "Windows does not list it any more"
        );
    }

    #[test]
    fn a_function_that_windows_does_not_have_is_an_error() {
        assert!(system_function("dxgi.dll", c"CreateDXGIFactory2").is_ok());
        assert_eq!(
            system_function("dxgi.dll", c"NoSuchFunction").unwrap_err(),
            "Windows has no NoSuchFunction in dxgi.dll"
        );
        assert!(system_function("no-such-file.dll", c"Any").is_err());
    }

    #[test]
    fn a_short_path_names_the_same_folder() {
        let dir = tempfile::tempdir().unwrap();
        let long = dir.path().join("a folder with a long name");
        std::fs::create_dir(&long).unwrap();
        std::fs::write(long.join("file"), "here").unwrap();
        let short = short_path(&long).unwrap();
        assert_eq!(std::fs::read_to_string(short.join("file")).unwrap(), "here");
        assert_eq!(short_path(&dir.path().join("nothing")), None);
    }

    #[test]
    fn the_error_mode_comes_back_also_after_a_panic() {
        // SAFETY: takes nothing and only returns the mode of this thread.
        let mode = || unsafe { GetThreadErrorMode() };
        let before = mode();
        let quiet = SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX;
        assert_eq!(with_no_error_dialogs(mode) & quiet, quiet);
        assert_eq!(mode(), before);
        // A mode that was set before stays on inside.
        // SAFETY: only sets the mode of this thread.
        unsafe { SetThreadErrorMode(before | SEM_NOGPFAULTERRORBOX, null_mut()) };
        let inside = with_no_error_dialogs(mode);
        assert_eq!(inside, before | SEM_NOGPFAULTERRORBOX | quiet);
        // SAFETY: as above.
        unsafe { SetThreadErrorMode(before, null_mut()) };
        let panicked = std::panic::catch_unwind(|| with_no_error_dialogs(|| panic!("stop")));
        assert!(panicked.is_err());
        assert_eq!(mode(), before);
    }
}
