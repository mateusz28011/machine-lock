//! Whether the machine can admit another command given the memory available now.

use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::files;
use crate::ledger::{self, Mutex};
use crate::pool::Pool;

const HISTORY: &str = "pressure-history.json";
const INTERVAL_MS: u64 = 60 * 1000;
const WINDOW_MS: u64 = 24 * 60 * INTERVAL_MS;
const LIMIT: usize = (WINDOW_MS / INTERVAL_MS) as usize;

/// Why to wait for memory, if a reading shows less available than the configured floor.
pub fn blocked(minimum: u64, observe: impl FnOnce(u64)) -> Option<String> {
    blocked_with(minimum, || {
        let available = available_memory()?;
        observe(available);
        Some(available)
    })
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

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Sample {
    at_ms: u64,
    available: u64,
    minimum: u64,
}

fn read_history(path: &Path) -> Vec<Sample> {
    files::read(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn retain_recent(samples: &mut Vec<Sample>, now: u64) {
    let window = now.saturating_sub(WINDOW_MS)..=now;
    samples.retain(|sample| window.contains(&sample.at_ms));
    samples.sort_by_key(|sample| sample.at_ms);
    samples.drain(..samples.len().saturating_sub(LIMIT));
}

fn write_due(now: SystemTime, modified: io::Result<SystemTime>) -> bool {
    modified
        .ok()
        .and_then(|time| now.duration_since(time).ok())
        .is_none_or(|age| age >= Duration::from_millis(INTERVAL_MS))
}

/// Keep occasional observations from real scheduler passes. A history failure must never delay
/// admission by turning into a queue error.
pub fn remember(directory: &Path, _mutex: &Mutex, available: u64, minimum: u64) {
    let path = directory.join(HISTORY);
    let modified = std::fs::symlink_metadata(&path).and_then(|data| data.modified());
    if !write_due(SystemTime::now(), modified) {
        return;
    }
    let at_ms = ledger::now();
    let mut samples = read_history(&path);
    samples.push(Sample {
        at_ms,
        available,
        minimum,
    });
    retain_recent(&mut samples, at_ms);
    if let Ok(text) = serde_json::to_string(&samples) {
        let _ = files::replace(&path, &text);
    }
}

pub fn history(pool: &Pool) -> Value {
    let mut samples = read_history(&pool.directory().join(HISTORY));
    retain_recent(&mut samples, ledger::now());
    summarize(&samples)
}

fn summarize(samples: &[Sample]) -> Value {
    let blocked = samples
        .iter()
        .filter(|sample| sample.available < sample.minimum)
        .count();
    let available = samples.iter().map(|sample| sample.available);
    let total: u128 = available.clone().map(u128::from).sum();
    let mean = total
        .checked_div(samples.len() as u128)
        .map(|mean| mean as u64);
    let last = samples.last();
    json!({
        "samples": samples.len(),
        "readings": samples,
        "blocked_samples": blocked,
        "min_available_bytes": available.min(),
        "mean_available_bytes": mean,
        "last_available_bytes": last.map(|sample| sample.available),
        "last_sample_at_ms": last.map(|sample| sample.at_ms),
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
    fn history_ages_out_old_samples_and_reports_only_the_retained_observations() {
        let now = WINDOW_MS + INTERVAL_MS;
        let mut history = vec![
            Sample {
                at_ms: 0,
                available: 2,
                minimum: 10,
            },
            Sample {
                at_ms: INTERVAL_MS,
                available: 30,
                minimum: 10,
            },
            Sample {
                at_ms: now + 1,
                available: 100,
                minimum: 10,
            },
        ];
        let sample = Sample {
            at_ms: now,
            available: 4,
            minimum: 12,
        };
        retain_recent(&mut history, now);
        history.push(sample);
        let result = summarize(&history);
        assert_eq!(result["samples"], 2);
        assert_eq!(result["blocked_samples"], 1);
        assert_eq!(result["min_available_bytes"], 4);
        assert_eq!(result["mean_available_bytes"], 17);
        assert_eq!(result["last_available_bytes"], 4);
        assert_eq!(result["last_sample_at_ms"], now);
    }

    #[test]
    fn one_write_per_interval_and_a_clock_rollback_allows_a_new_sample() {
        use std::time::{Duration, UNIX_EPOCH};

        let previous = UNIX_EPOCH + Duration::from_secs(60);
        assert!(!write_due(previous, Ok(previous)));
        assert!(!write_due(
            previous + Duration::from_millis(INTERVAL_MS - 1),
            Ok(previous)
        ));
        assert!(write_due(
            previous + Duration::from_millis(INTERVAL_MS),
            Ok(previous)
        ));
        assert!(write_due(UNIX_EPOCH, Ok(previous)));
    }

    #[test]
    fn stalled_clocks_or_bad_history_cannot_overflow_the_history() {
        let mut history = vec![
            Sample {
                at_ms: WINDOW_MS,
                available: u64::MAX,
                minimum: 1
            };
            LIMIT + 30
        ];
        retain_recent(&mut history, WINDOW_MS);
        assert!(history.len() <= LIMIT);
        let result = summarize(&history);
        assert_eq!(result["mean_available_bytes"], u64::MAX);
        assert_eq!(
            summarize(&[])["mean_available_bytes"],
            serde_json::Value::Null
        );
    }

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
