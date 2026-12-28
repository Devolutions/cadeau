use core::ffi::{c_char, CStr};
use std::path::PathBuf;

/// Reads a path received from C, encoded in UTF-8 on Windows. Returns `None` if it is null.
///
/// # Safety
///
/// `path` must be null or point to a null-terminated string.
pub(crate) unsafe fn from_utf8(path: *const c_char) -> Option<PathBuf> {
    // SAFETY: Same contract.
    let path = unsafe { bytes(path) }?;
    #[cfg(windows)]
    let path = String::from_utf8_lossy(path).into_owned();
    #[cfg(unix)]
    let path = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(path);
    Some(PathBuf::from(path))
}

/// Reads a path received from C, encoded in UTF-8 or in the ANSI code page on Windows. Returns `None` if it is null.
///
/// The bindings disagree on the encoding. Text in an ANSI code page is almost never valid UTF-8, unless both are the
/// same.
///
/// # Safety
///
/// `path` must be null or point to a null-terminated string.
pub(crate) unsafe fn from_utf8_or_ansi(path: *const c_char) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        // SAFETY: Same contract.
        let path = unsafe { bytes(path) }?;
        if core::str::from_utf8(path).is_err() {
            return ansi::decode(path).map(PathBuf::from);
        }
    }
    // SAFETY: Same contract.
    unsafe { from_utf8(path) }
}

/// # Safety
///
/// `text` must be null or point to a null-terminated string, which must live as long as the result.
unsafe fn bytes<'a>(text: *const c_char) -> Option<&'a [u8]> {
    if text.is_null() {
        return None;
    }
    // SAFETY: It is not null, and the caller guarantees the rest.
    Some(unsafe { CStr::from_ptr(text) }.to_bytes())
}

#[cfg(windows)]
mod ansi {
    use core::ptr;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};

    pub(super) fn decode(text: &[u8]) -> Option<OsString> {
        let text_len = i32::try_from(text.len()).ok()?;
        // SAFETY: `text` is readable for the given length, and a size of 0 means that nothing is written.
        let wide_len = unsafe { MultiByteToWideChar(CP_ACP, 0, text.as_ptr(), text_len, ptr::null_mut(), 0) };
        let mut wide = vec![0u16; usize::try_from(wide_len).ok()?];
        // SAFETY: `text` is readable and `wide` writable, for the given lengths.
        let written = unsafe { MultiByteToWideChar(CP_ACP, 0, text.as_ptr(), text_len, wide.as_mut_ptr(), wide_len) };
        (written != 0 && written == wide_len).then(|| OsString::from_wide(&wide))
    }
}
