//! The title's `Sleep`, for its zero timeout: a yield.
//!
//! The title's frame pacing waits on a memory word (`MONITORX`/`MWAITX`)
//! and calls `Sleep(0)` each time that wait times out, some 20,000 times a
//! second. Wine makes it `NtDelayExecution`, then `NtYieldExecution`:
//! `getrusage`, `sched_yield` and `getrusage` again, three system calls
//! each, only to tell whether a yield happened, which `Sleep` ignores.
//! `VICTORY_YIELD` picks what a zero timeout does instead (see [`Yield`]);
//! any other timeout goes to the host's `Sleep`. Only the title's imports
//! are bound here: our own sleeps call the host directly.
#![allow(non_snake_case)]

use std::sync::OnceLock;

use crate::{HleModule, hle_export};

/// What a zero-timeout `Sleep` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Yield {
    /// `wine`: the host's `Sleep(0)`, as without this module.
    Wine,
    /// `spin` or `spin:<n>`: `n` pause instructions, no system call; the
    /// core stays the title's (a sibling hardware thread gets its share).
    Spin(u32),
    /// `sleep:<us>`: a real sleep of at least `us` microseconds, giving the
    /// core away (Linux's timer slack, 50 us by default, comes on top).
    Sleep(u32),
}

/// Pauses of a bare `spin`: about the time Wine's yield takes.
const SPIN: u32 = 64;

/// A `VICTORY_YIELD` value; empty is `wine`. A count follows `:` or `-`
/// (the menu keeps only letters, digits, `-`, `_` and `.`).
fn parse(value: &str) -> Option<Yield> {
    let value = value.trim().to_ascii_lowercase();
    match value.as_str() {
        "" | "wine" => return Some(Yield::Wine),
        "spin" => return Some(Yield::Spin(SPIN)),
        _ => {}
    }
    let (kind, n) = value.split_once([':', '-'])?;
    let n: u32 = n.trim().parse().ok()?;
    match kind {
        "spin" if (1..=10_000).contains(&n) => Some(Yield::Spin(n)),
        "sleep" if (1..=1000).contains(&n) => Some(Yield::Sleep(n)),
        _ => None,
    }
}

/// The mode, read once.
fn mode() -> Yield {
    static MODE: OnceLock<Yield> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("VICTORY_YIELD").unwrap_or_default();
        let mode = parse(&value).unwrap_or_else(|| {
            tracing::warn!(
                value = value.trim(),
                "VICTORY_YIELD: expected wine, spin, spin:<1 to 10000> or sleep:<1 to 1000>; using wine"
            );
            Yield::Wine
        });
        tracing::info!(?mode, "the title's Sleep(0)");
        mode
    })
}

pub(crate) extern "system" fn Sleep(ms: u32) {
    if ms != 0 {
        host::sleep(ms);
        return;
    }
    victory_gpu::title_yielded();
    match mode() {
        Yield::Wine => host::sleep(0),
        Yield::Spin(n) => {
            for _ in 0..n {
                std::hint::spin_loop();
            }
        }
        Yield::Sleep(us) => host::delay(us),
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "sleep",
        dlls: &["api-ms-win-core-synch-*", "kernel32.dll", "kernelbase.dll"],
        exports: vec![hle_export!(Sleep)],
    }
}

mod host {
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtDelayExecution(alertable: u8, interval: *const i64) -> i32;
    }

    pub(super) fn sleep(ms: u32) {
        // SAFETY: plain wait.
        unsafe { windows_sys::Win32::System::Threading::Sleep(ms) };
    }

    /// Waits `us` microseconds, not alertable.
    pub(super) fn delay(us: u32) {
        // Relative, in 100 ns units.
        let interval = -10 * i64::from(us);
        // SAFETY: reads the interval, which outlives the call.
        unsafe { NtDelayExecution(0, &interval) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_parse() {
        assert_eq!(parse(""), Some(Yield::Wine));
        assert_eq!(parse(" Wine "), Some(Yield::Wine));
        assert_eq!(parse("spin"), Some(Yield::Spin(SPIN)));
        assert_eq!(parse("spin:200"), Some(Yield::Spin(200)));
        assert_eq!(parse("sleep:50"), Some(Yield::Sleep(50)));
        assert_eq!(parse("sleep-100"), Some(Yield::Sleep(100)));
        for bad in [
            "nt",
            "sleep",
            "sleep:0",
            "sleep:5000",
            "spin:0",
            "sleep:x",
            "1",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_zero_is_a_yield() {
        // Whatever the mode, a non-zero timeout still waits.
        let at = std::time::Instant::now();
        Sleep(2);
        assert!(at.elapsed() >= std::time::Duration::from_millis(1));
        Sleep(0);
        host::delay(100);
    }
}
