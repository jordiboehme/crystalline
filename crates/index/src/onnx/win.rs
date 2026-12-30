//! The Windows calls behind [`guard`](super::guard): each one reads a fact
//! or sets the error mode, and decides nothing. A call that fails gives the
//! answer that ends on the CPU.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR,
};
use windows_sys::Win32::Globalization::{
    CP_UTF8, GetACP, WC_ERR_INVALID_CHARS, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte,
};
use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetThreadErrorMode, THREAD_ERROR_MODE,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_64KEY, REG_DWORD, REG_SZ, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use super::guard::{
    DEVELOPER_MODE_POLICY_KEY, DEVELOPER_MODE_SETTINGS_KEY, DEVELOPER_MODE_VALUE, DeveloperMode,
    KeyRead,
};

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

/// Whether a file lies in the system directory.
pub fn in_system_directory(name: &str) -> bool {
    system_directory().is_some_and(|dir| dir.join(name).is_file())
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
    let mut text = [0u16; 128];
    let (kind, bytes) = key.query("Version", &mut text).ok()?;
    if kind != REG_SZ {
        return None;
    }
    let text = &text[..(bytes / 2).min(text.len())];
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

    /// Reads a value into `data`: its type and its length in bytes. A value
    /// that is longer than `data` is an error.
    fn query<T: Copy>(&self, name: &str, data: &mut [T]) -> Result<(u32, usize), WIN32_ERROR> {
        let name = wide(name).ok_or(ERROR_PATH_NOT_FOUND)?;
        let mut kind = 0;
        let mut bytes = size_of_val(data) as u32;
        // SAFETY: the key is open until `self` is dropped, `name` ends with a
        // zero, and `bytes` holds the size of `data`, so nothing is written
        // past its end. Every caller passes plain integers, for which any
        // bytes are a value.
        let code = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                null(),
                &mut kind,
                data.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if code == ERROR_SUCCESS {
            Ok((kind, bytes as usize))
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
    let mut number = [0u32];
    match key.query(value, &mut number) {
        Ok((REG_DWORD, 4)) => KeyRead::Dword(number[0]),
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
    let mut old = 0;
    // SAFETY: only sets the mode of this thread, and `old` is a valid place
    // for the old one. It fails only for a mode that does not exist.
    unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX, &mut old) };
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
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let name = wide(name).expect("a name without a zero");
    // SAFETY: `name` ends with a zero. The handle is only compared, and the
    // call does not keep the DLL loaded.
    !unsafe { GetModuleHandleW(name.as_ptr()) }.is_null()
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Diagnostics::Debug::GetThreadErrorMode;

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
    fn the_system_directory_holds_the_files_of_windows() {
        assert!(in_system_directory("kernel32.dll"));
        assert!(!in_system_directory("no-such-file.dll"));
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
        let panicked = std::panic::catch_unwind(|| with_no_error_dialogs(|| panic!("stop")));
        assert!(panicked.is_err());
        assert_eq!(mode(), before);
    }
}
