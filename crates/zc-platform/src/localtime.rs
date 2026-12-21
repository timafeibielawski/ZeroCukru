//! The local time zone's offset from UTC, for showing message times.

/// Seconds to add to a Unix time to get local wall-clock time (DST aware,
/// for that moment). Zero where it can't be found.
#[cfg(windows)]
pub fn utc_offset_secs(unix: u64) -> i64 {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    };
    const EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let ticks = unix.saturating_mul(10_000_000).saturating_add(EPOCH_TICKS);
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: plain conversions between plain structures.
    unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        let mut back: FILETIME = std::mem::zeroed();
        if FileTimeToSystemTime(&ft, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0
            || SystemTimeToFileTime(&local, &mut back) == 0
        {
            return 0;
        }
        let local_ticks = (u64::from(back.dwHighDateTime) << 32) | u64::from(back.dwLowDateTime);
        (local_ticks as i64 - ticks as i64) / 10_000_000
    }
}

#[cfg(not(windows))]
pub fn utc_offset_secs(_: u64) -> i64 {
    0
}
