//! The limit of open files of this process.

/// More than all connections, session files and libraries together ever need. macOS refuses values
/// above 10240.
const OPEN_FILES: libc::rlim_t = 4096;

/// A Mac app that is opened from the Finder may have only 256 open files. When they are used up,
/// nothing can be saved, exported or answered. Never lowers the limit.
pub fn raise_open_files() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is valid for writes, and the call keeps no pointer to it.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0 {
        tracing::warn!(
            "cannot read the limit of open files: {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    let wanted = OPEN_FILES.min(limit.rlim_max);
    if limit.rlim_cur >= wanted {
        return;
    }
    limit.rlim_cur = wanted;
    // SAFETY: `limit` is valid for reads, and the call keeps no pointer to it.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) } != 0 {
        tracing::warn!(
            "cannot raise the limit of open files: {}",
            std::io::Error::last_os_error()
        );
    }
}
