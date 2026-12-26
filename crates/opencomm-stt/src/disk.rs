//! Free space of a disk.

use std::path::Path;

/// Bytes that this user can still write into the folder. `None` when the system does not tell.
///
/// macOS can count less than the Finder shows, which adds the files that it may delete by itself.
#[cfg(unix)]
pub(crate) fn free(folder: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    // The types of the fields differ between macOS and Linux.
    fn wide(n: impl Into<u64>) -> u64 {
        n.into()
    }
    let folder = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: the path ends with a zero, the pointer is valid, and all zero is a valid `statvfs`.
    let info = unsafe {
        if libc::statvfs(folder.as_ptr(), info.as_mut_ptr()) != 0 {
            return None;
        }
        info.assume_init()
    };
    wide(info.f_bavail).checked_mul(wide(info.f_frsize))
}

#[cfg(not(unix))]
pub(crate) fn free(_: &Path) -> Option<u64> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn reads_the_free_space() {
        assert!(free(&std::env::temp_dir()).is_some_and(|bytes| bytes > 0));
        assert_eq!(free(Path::new("/no/such/folder")), None);
    }
}
