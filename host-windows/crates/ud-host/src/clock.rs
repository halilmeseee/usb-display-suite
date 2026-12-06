//! The single host clock (PROTOCOL.md §2.4): QueryPerformanceCounter in µs.
//! Desktop Duplication (`LastPresentTime`) and WASAPI (`u64QPCPosition`) report
//! times on this same clock, so audio and video timestamps are comparable.

use std::sync::OnceLock;

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

static FREQ: OnceLock<i64> = OnceLock::new();

fn freq() -> i64 {
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe { QueryPerformanceFrequency(&mut f).expect("QueryPerformanceFrequency") };
        f.max(1)
    })
}

/// Converts raw QPC ticks to microseconds.
pub fn qpc_to_us(ticks: i64) -> u64 {
    ((ticks.max(0) as i128 * 1_000_000) / freq() as i128) as u64
}

/// Current host time in microseconds.
pub fn now_us() -> u64 {
    let mut t = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut t);
    }
    qpc_to_us(t)
}

/// WASAPI's `u64QPCPosition` is already QPC converted to 100 ns units.
pub fn hns_to_us(hns: u64) -> u64 {
    hns / 10
}
