// SPDX-License-Identifier: MIT

//! The local date and time of day, for naming clips.
//!
//! The standard library tells the time as seconds since 1970 and knows nothing of time zones,
//! and a clip named in UTC would be named for the wrong hour. `localtime_r` of the C library
//! knows the zone of the machine. The program is linked to that library anyway, so the function
//! is declared here by hand, and no crate is needed for it.
//!
//! This is the only module outside `vulkan` with `unsafe` code.

#![allow(unsafe_code, reason = "the C library is a C interface")]

use core::{
    ffi::{
        c_char,
        c_int,
        c_long, //
    },
    ptr, //
};
use std::time::{
    SystemTime,
    UNIX_EPOCH, //
};

/// `time_t` of `<time.h>`: seconds since 1970. It is a `long` in glibc on every machine, and in
/// musl on every 64-bit one.
type TimeT = c_long;

/// `struct tm` of `<time.h>`, as glibc and musl declare it for Linux.
///
/// The first nine members are those ISO C names, in the order both libraries keep. Both add the
/// last two, which makes the structure 56 bytes on a 64-bit machine: 36 bytes of `int`, 4 of
/// padding, a `long` and a pointer. `localtime_r` writes all of it, so all of it is declared,
/// though only six members are read.
#[repr(C)]
struct Tm {
    /// Seconds after the minute, 0 to 60.
    tm_sec: c_int,
    /// Minutes after the hour, 0 to 59.
    tm_min: c_int,
    /// Hours since midnight, 0 to 23.
    tm_hour: c_int,
    /// Day of the month, 1 to 31.
    tm_mday: c_int,
    /// Months since January, 0 to 11.
    tm_mon: c_int,
    /// Years since 1900.
    tm_year: c_int,
    /// Days since Sunday.
    tm_wday: c_int,
    /// Days since the first of January.
    tm_yday: c_int,
    /// Whether daylight saving time is in effect.
    tm_isdst: c_int,
    /// Seconds east of UTC.
    tm_gmtoff: c_long,
    /// The abbreviation of the time zone, which the library owns.
    tm_zone: *const c_char,
}

/// What `tm_year` counts from.
const TM_YEAR_BASE: i64 = 1900;
/// What `tm_mon` lacks to be the number of a month.
const TM_MONTH_BASE: c_int = 1;

unsafe extern "C" {
    /// `localtime_r(3)`: writes the local time at `time` to `result` and returns `result`, or
    /// returns null if the year does not fit in an `int`. It reads the time zone from the `TZ`
    /// variable or `/etc/localtime` the first time it is called.
    fn localtime_r(time: *const TimeT, result: *mut Tm) -> *mut Tm;
}

/// A date and a time of day in the time zone of the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LocalTime {
    /// The year.
    pub(crate) year: i64,
    /// The month, from 1.
    pub(crate) month: u8,
    /// The day of the month, from 1.
    pub(crate) day: u8,
    /// The hour, 0 to 23.
    pub(crate) hour: u8,
    /// The minute.
    pub(crate) minute: u8,
    /// The second, which is 60 in a leap second.
    pub(crate) second: u8,
}

impl LocalTime {
    /// Returns the local time at `time`, or `None` if the C library cannot tell it.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "for saving, which a later commit adds")
    )]
    pub(crate) fn at(time: SystemTime) -> Option<Self> {
        let seconds = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
        let seconds = TimeT::try_from(seconds).ok()?;
        let mut tm = Tm {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 0,
            tm_mon: 0,
            tm_year: 0,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
            tm_gmtoff: 0,
            tm_zone: ptr::null(),
        };
        // SAFETY: Both pointers are to live values of the types the function takes, `tm` has
        // the layout of the C structure, and the function keeps neither pointer.
        let result = unsafe { localtime_r(&raw const seconds, &raw mut tm) };
        if result.is_null() {
            return None;
        }

        let field = |value: c_int| u8::try_from(value).ok();
        Some(Self {
            year: i64::from(tm.tm_year) + TM_YEAR_BASE,
            month: field(tm.tm_mon + TM_MONTH_BASE)?,
            day: field(tm.tm_mday)?,
            hour: field(tm.tm_hour)?,
            minute: field(tm.tm_min)?,
            second: field(tm.tm_sec)?,
        })
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "a failed test may panic")]

    use core::{
        mem::offset_of,
        time::Duration, //
    };

    use super::*;

    #[test]
    fn given_the_c_declaration_when_layouts_are_compared_then_the_structure_matches() {
        // Nine 4-byte `int`s from offset 0, then padding to the 8-byte `long`.
        assert_eq!(
            [
                offset_of!(Tm, tm_sec),
                offset_of!(Tm, tm_min),
                offset_of!(Tm, tm_hour),
                offset_of!(Tm, tm_mday),
                offset_of!(Tm, tm_mon),
                offset_of!(Tm, tm_year),
                offset_of!(Tm, tm_wday),
                offset_of!(Tm, tm_yday),
                offset_of!(Tm, tm_isdst),
                offset_of!(Tm, tm_gmtoff),
                offset_of!(Tm, tm_zone),
            ],
            [0, 4, 8, 12, 16, 20, 24, 28, 32, 40, 48]
        );
        assert_eq!(size_of::<Tm>(), 56);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri does not call into the C library")]
    fn given_noon_utc_in_mid_january_when_converted_then_the_date_is_that_day_or_the_next() {
        // 2000-01-15 12:00:00 UTC. Time zones lie between 12 hours behind UTC and 14 ahead,
        // all by whole minutes, so everywhere it is the 15th or the 16th of January 2000.
        let noon = UNIX_EPOCH + Duration::from_secs(947_937_600);

        let local = LocalTime::at(noon).unwrap();

        assert_eq!((local.year, local.month), (2000, 1));
        assert!(local.day == 15 || local.day == 16);
        assert_eq!(local.second, 0);
    }
}
