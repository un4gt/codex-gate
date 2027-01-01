use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use time::format_description;
use time::{Duration, OffsetDateTime};

static LAST_ALLOCATOR_TRIM_MS: AtomicI64 = AtomicI64::new(0);

pub fn now_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    dur.as_millis() as i64
}

pub fn today_yyyymmdd_utc() -> String {
    let now = OffsetDateTime::now_utc();
    // YYYYMMDD
    let fmt = format_description::parse("[year][month][day]").expect("valid time format");
    now.format(&fmt).unwrap_or_else(|_| "19700101".to_string())
}

pub fn yyyymmdd_utc_days_ago(days_back: i64) -> String {
    let fmt = format_description::parse("[year][month][day]").expect("valid time format");
    let now = OffsetDateTime::now_utc() - Duration::days(days_back.max(0));
    now.format(&fmt).unwrap_or_else(|_| "19700101".to_string())
}

pub fn process_resident_memory_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("VmRSS:") else {
            continue;
        };
        let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        return Some(kb.saturating_mul(1024));
    }
    None
}

pub fn new_ulid() -> String {
    ulid::Ulid::new().to_string()
}

/// Advise the system allocator to release unused free pages back to the OS
/// after bursty background tasks (catalog sync, receipt PNG rasterization, migrations).
pub fn trim_allocator_memory() {
    LAST_ALLOCATOR_TRIM_MS.store(now_ms(), Ordering::Relaxed);
    #[cfg(all(
        target_os = "linux",
        target_env = "gnu",
        not(any(feature = "mimalloc", feature = "jemalloc"))
    ))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: glibc's `malloc_trim` is thread-safe and reclaims unused pages across arenas.
        unsafe {
            let _ = malloc_trim(0);
        }
    }
}

/// Rate-limited allocator trim for request/stream completion paths so high-QPS traffic
/// pays only an atomic load while large-context turns still return free pages promptly.
pub fn maybe_trim_allocator_memory(min_interval_ms: i64) {
    let now = now_ms();
    let prev = LAST_ALLOCATOR_TRIM_MS.load(Ordering::Relaxed);
    if now.saturating_sub(prev) < min_interval_ms.max(0) {
        return;
    }
    if LAST_ALLOCATOR_TRIM_MS
        .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        trim_allocator_memory();
    }
}
