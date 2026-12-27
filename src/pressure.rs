//! Whether the machine can admit another command given the memory available now.

/// Why to wait for memory, if a reading shows less available than the configured floor.
pub fn blocked(min_free_memory: u64) -> Option<String> {
    blocked_with(min_free_memory, available_memory)
}

fn blocked_with(minimum: u64, sample: impl FnOnce() -> Option<u64>) -> Option<String> {
    if minimum == 0 {
        return None;
    }
    let available = sample()?;
    (available < minimum).then(|| {
        format!("available memory is {available} B · pressure.min_free_memory requires {minimum} B")
    })
}

#[cfg(target_os = "linux")]
fn available_memory() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    meminfo(&text)
}

#[cfg(target_os = "linux")]
fn meminfo(text: &str) -> Option<u64> {
    // The kernel estimates what can be used without swapping, including reclaimable cache.
    let mut fields = text
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .split_whitespace();
    let kib = fields.next()?.parse::<u64>().ok()?;
    if fields.next()? != "kB" {
        return None;
    }
    kib.checked_mul(1024)
}

#[cfg(target_os = "macos")]
#[allow(deprecated)] // libc recommends an extra crate for Mach APIs.
fn available_memory() -> Option<u64> {
    unsafe extern "C" {
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }

    // Mach writes up to the supplied count of integers. Older kernels may write fewer.
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    let host = unsafe { libc::mach_host_self() };
    let result = unsafe {
        let result = libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            (&raw mut stats).cast(),
            &mut count,
        );
        mach_port_deallocate(libc::mach_task_self(), host);
        result
    };
    if result != libc::KERN_SUCCESS || count < 3 {
        return None;
    }
    let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    // Inactive pages are an estimate of what else the kernel can reclaim. Speculative pages
    // already count as free in this API.
    let pages = u64::from(stats.free_count) + u64::from(stats.inactive_count);
    pages.checked_mul(page_size)
}

#[cfg(windows)]
fn available_memory() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..MEMORYSTATUSEX::default()
    };
    let known = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
    known.then_some(status.ullAvailPhys)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn available_memory() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disabled_gate_never_samples_memory() {
        assert_eq!(blocked_with(0, || panic!("disabled")), None);
    }

    #[test]
    fn only_a_known_shortage_blocks_admission() {
        assert_eq!(blocked_with(40, || None), None);
        assert_eq!(blocked_with(40, || Some(40)), None);
        assert_eq!(blocked_with(40, || Some(41)), None);
        assert!(blocked_with(40, || Some(39)).unwrap().contains("39 B"));
        assert!(blocked_with(40, || Some(0)).is_some());
        assert!(blocked_with(u64::MAX, || Some(u64::MAX - 1)).is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn meminfo_reports_available_memory_in_kibibytes() {
        assert_eq!(
            meminfo("MemFree: 1 kB\nMemAvailable:      1536 kB\nSwapFree: 4096 kB"),
            Some(1536 * 1024)
        );
        assert_eq!(meminfo("MemFree: 123 kB"), None);
        assert_eq!(meminfo("MemAvailable: 1 MB"), None);
        assert_eq!(meminfo("MemAvailable: 18446744073709551615 kB"), None);
    }
}
