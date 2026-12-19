//! A counting allocator for exact, repeatable allocation measurements.
//!
//! Process sampling (RSS, PSS) shows what the kernel gave the process. It
//! cannot show which code asked for the bytes, and it changes with the
//! allocator and the build profile. This crate counts each request instead.
//! The counts depend only on the code and the workload, so a test can put a
//! budget on them.
//!
//! [`measure`] covers the whole process, because Tokio moves file reads to
//! its blocking threads. [`measure`] holds a lock, so two measurements never
//! overlap. Build helper data (a mock server payload, for example) before the
//! measurement, so that a helper thread adds almost nothing to the counts.
//! Use [`measure_thread`] for synchronous work that needs exact counts while
//! the test harness or another thread is allocating.
//!
//! To use it, a test binary sets the allocator once:
//!
//! ```ignore
//! #[global_allocator]
//! static ALLOC: sawyer_membench::CountingAlloc = sawyer_membench::CountingAlloc;
//! ```

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static TOTAL: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicUsize = AtomicUsize::new(0);
static MEASURING: Mutex<()> = Mutex::new(());

/// Read-only process counters. Concurrent allocations can occur between loads;
/// this is an observation, not an atomic snapshot or a new measurement window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CounterSnapshot {
    pub live_bytes: usize,
    pub peak_bytes: usize,
    pub total_bytes: usize,
    pub calls: usize,
}

/// Read counters without resetting them or taking the measurement lock.
/// `peak_bytes` is absolute live bytes since the latest `measure` reset.
pub fn counters() -> CounterSnapshot {
    CounterSnapshot {
        live_bytes: LIVE.load(Relaxed),
        peak_bytes: PEAK.load(Relaxed),
        total_bytes: TOTAL.load(Relaxed),
        calls: CALLS.load(Relaxed),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn counter_reads_do_not_reset_or_lock_the_measurement() {
        // This binary intentionally has no counting global allocator. Reading
        // inside measure must neither deadlock nor change the zero counters.
        let ((a, b), stats) = super::measure(|| (super::counters(), super::counters()));
        assert_eq!(a, super::CounterSnapshot::default());
        assert_eq!(a, b);
        assert_eq!(stats.total_bytes, 0);
        assert_eq!(stats.peak_bytes, 0);
    }
}

/// The system allocator, with process-wide counters.
pub struct CountingAlloc;

fn on_alloc(size: usize) {
    record_thread_allocation(size, 0);
    let now = LIVE.fetch_add(size, Relaxed).wrapping_add(size);
    PEAK.fetch_max(now, Relaxed);
    TOTAL.fetch_add(size, Relaxed);
    CALLS.fetch_add(1, Relaxed);
}

fn on_dealloc(size: usize) {
    record_thread_allocation(0, size);
    LIVE.fetch_sub(size, Relaxed);
}

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged. The counters never touch the returned memory.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc(layout);
        if !ptr.is_null() {
            on_alloc(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc_zeroed(layout);
        if !ptr.is_null() {
            on_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
        on_dealloc(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = System.realloc(ptr, layout, new_size);
        if !new_ptr.is_null() {
            on_dealloc(layout.size());
            on_alloc(new_size);
        }
        new_ptr
    }
}

/// What one workload asked of the allocator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllocStats {
    /// Sum of the sizes of all requests. This is the allocation churn.
    pub total_bytes: usize,
    /// Count of requests.
    pub calls: usize,
    /// Largest live size during the workload, above the live size at its start.
    pub peak_bytes: usize,
    /// Live size at the end, above the live size at the start. The workload's
    /// return value is still alive at this point, so it counts.
    pub retained_bytes: usize,
}

impl AllocStats {
    /// One table row: `name total peak retained calls`.
    pub fn row(&self, name: &str) -> String {
        format!(
            "{name:<40} total={:>14} peak={:>12} retained={:>12} calls={:>10}",
            self.total_bytes, self.peak_bytes, self.retained_bytes, self.calls
        )
    }
}

/// Run `work` and return its value with the allocation counts of the process.
///
/// Only one measurement runs at a time. The counts are zero unless the binary
/// set [`CountingAlloc`] as its global allocator.
pub fn measure<T>(work: impl FnOnce() -> T) -> (T, AllocStats) {
    // A panic in another measurement poisons the lock. The counters are still
    // valid, so continue.
    let _guard = MEASURING.lock().unwrap_or_else(|e| e.into_inner());
    let live_before = LIVE.load(Relaxed);
    let total_before = TOTAL.load(Relaxed);
    let calls_before = CALLS.load(Relaxed);
    PEAK.store(live_before, Relaxed);
    let value = work();
    let stats = AllocStats {
        total_bytes: TOTAL.load(Relaxed).wrapping_sub(total_before),
        calls: CALLS.load(Relaxed).wrapping_sub(calls_before),
        peak_bytes: PEAK.load(Relaxed).saturating_sub(live_before),
        retained_bytes: LIVE.load(Relaxed).saturating_sub(live_before),
    };
    (value, stats)
}

#[derive(Clone, Copy, Default)]
struct ThreadSample {
    live_delta: isize,
    stats: AllocStats,
}

thread_local! {
    static THREAD_SAMPLE: Cell<Option<ThreadSample>> = const { Cell::new(None) };
}

fn record_thread_allocation(allocated: usize, freed: usize) {
    let _ = THREAD_SAMPLE.try_with(|slot| {
        if let Some(mut sample) = slot.get() {
            sample.live_delta += allocated as isize - freed as isize;
            let live = sample.live_delta.max(0) as usize;
            sample.stats.retained_bytes = live;
            sample.stats.peak_bytes = sample.stats.peak_bytes.max(live);
            sample.stats.total_bytes += allocated;
            sample.stats.calls += usize::from(allocated != 0);
            slot.set(Some(sample));
        }
    });
}

/// Count allocations and frees on the calling thread during synchronous work.
/// Background threads still contribute to the ordinary process-wide counters.
pub fn measure_thread<T>(work: impl FnOnce() -> T) -> (T, AllocStats) {
    struct Window;
    impl Drop for Window {
        fn drop(&mut self) {
            THREAD_SAMPLE.set(None);
        }
    }
    assert!(THREAD_SAMPLE.get().is_none(), "nested thread measurement");
    THREAD_SAMPLE.set(Some(ThreadSample::default()));
    let _window = Window;
    let result = work();
    (result, THREAD_SAMPLE.get().expect("active window").stats)
}
