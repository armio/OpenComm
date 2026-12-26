//! Memory of the computer.

/// Installed memory in bytes.
pub(crate) fn total() -> Option<u64> {
    static TOTAL: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *TOTAL.get_or_init(|| read().filter(|bytes| *bytes > 0))
}

#[cfg(target_os = "macos")]
fn read() -> Option<u64> {
    let mut bytes = 0u64;
    let mut size = size_of::<u64>();
    // SAFETY: the name ends with a zero, and `size` is the size of the buffer behind the pointer.
    let status = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&raw mut bytes).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0 && size == size_of::<u64>()).then_some(bytes)
}

#[cfg(not(target_os = "macos"))]
fn read() -> Option<u64> {
    parse(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

#[cfg(any(test, not(target_os = "macos")))]
fn parse(meminfo: &str) -> Option<u64> {
    let line = meminfo.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    kib.checked_mul(1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_memory_of_this_computer() {
        let bytes = total().expect("known on macOS and Linux");
        assert!((1 << 28..1 << 45).contains(&bytes), "{bytes}");
    }

    #[test]
    fn parses_only_what_it_knows() {
        let text = "MemTotal:       16374520 kB\nMemFree:  1 kB\n";
        assert_eq!(parse(text), Some(16_374_520 * 1024));
        assert_eq!(parse("MemFree: 1 kB"), None);
        assert_eq!(parse("MemTotal: many kB"), None);
    }
}
