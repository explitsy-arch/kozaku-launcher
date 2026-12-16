//! Kozaku background mode: while another program's window is in front
//! (Alt-Tab, a browser, Discord), the game is held to a low frame rate and its
//! process drops to below-normal priority, so the rest of the PC stays smooth.
//! Clicking back into the game restores full speed and the priority it had.
//!
//! A window has to stay in front for [`GRACE`] before the game slows down, so
//! short pop-ups (a screenshot tool, notifications, overlays) never stutter it.
//!
//! `LARP_BACKGROUND_FPS`: the frame rate held to in the background (default
//! 15; `0` or `off` turns background mode off; 5 to 60).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const DEFAULT_FPS: u32 = 15;
/// How long another window must stay in front before the game slows down.
const GRACE: Duration = Duration::from_millis(1500);

/// Whether a window that came in front at `away_since` has stayed there long enough.
fn grace_over(away_since: Duration, now: Duration) -> bool {
    now.saturating_sub(away_since) >= GRACE
}

/// Background frame rate asked for, `None` when off.
fn parse_fps(asked: Option<&str>) -> Option<u32> {
    match asked.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None | Some("") => Some(DEFAULT_FPS),
        Some("0" | "off" | "false" | "no") => None,
        Some(v) => Some(v.parse::<u32>().map_or(DEFAULT_FPS, |n| n.clamp(5, 60))),
    }
}

fn fps() -> Option<u32> {
    static FPS: OnceLock<Option<u32>> = OnceLock::new();
    *FPS.get_or_init(|| {
        let fps = parse_fps(std::env::var("LARP_BACKGROUND_FPS").ok().as_deref());
        match fps {
            Some(n) => tracing::info!(fps = n, "Kozaku background mode: on; the game slows to this rate and below-normal priority while another window is in front (LARP_BACKGROUND_FPS=0 turns it off)"),
            None => tracing::info!("Kozaku background mode: off (LARP_BACKGROUND_FPS)"),
        }
        fps
    })
}

/// Whether the window in front belongs to this process (the game, its
/// overlays). No window in front (desktop switching) counts as in front.
#[cfg(windows)]
fn game_in_front() -> bool {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: plain Win32 queries on any window handle.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return true;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid == 0 || pid == GetCurrentProcessId()
    }
}

#[cfg(not(windows))]
fn game_in_front() -> bool {
    true
}

static IN_BACKGROUND: AtomicBool = AtomicBool::new(false);
/// The process priority class before background mode lowered it.
static SAVED_CLASS: AtomicU32 = AtomicU32::new(0);
/// Microseconds since `epoch()` of the last present let through.
static LAST_US: AtomicU64 = AtomicU64::new(0);
/// Microseconds since `epoch()` plus one when another window came in front, 0 while the game is.
static AWAY_SINCE_US: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

#[cfg(windows)]
fn lower_priority() {
    use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass, SetPriorityClass};
    // SAFETY: the process's own pseudo handle.
    unsafe {
        let process = GetCurrentProcess();
        SAVED_CLASS.store(GetPriorityClass(process), Ordering::Relaxed);
        let _ = SetPriorityClass(process, BELOW_NORMAL_PRIORITY_CLASS);
    }
}

#[cfg(windows)]
fn restore_priority() {
    use windows::Win32::System::Threading::{GetCurrentProcess, NORMAL_PRIORITY_CLASS, PROCESS_CREATION_FLAGS, SetPriorityClass};
    let saved = SAVED_CLASS.load(Ordering::Relaxed);
    let class = if saved == 0 { NORMAL_PRIORITY_CLASS } else { PROCESS_CREATION_FLAGS(saved) };
    // SAFETY: the process's own pseudo handle.
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), class);
    }
}

#[cfg(not(windows))]
fn lower_priority() {}
#[cfg(not(windows))]
fn restore_priority() {}

/// Called once per present, before it: in the background, waits so presents
/// come no faster than the background rate.
pub(crate) fn pace() {
    let Some(rate) = fps() else { return };
    let front = game_in_front();
    let was_back = IN_BACKGROUND.load(Ordering::Relaxed);
    if front {
        AWAY_SINCE_US.store(0, Ordering::Relaxed);
        if was_back {
            IN_BACKGROUND.store(false, Ordering::Relaxed);
            restore_priority();
            tracing::info!("Kozaku background mode: the game is in front again; full speed and priority");
        }
        LAST_US.store(epoch().elapsed().as_micros() as u64, Ordering::Relaxed);
        return;
    }
    if !was_back {
        let now = epoch().elapsed();
        let away = AWAY_SINCE_US.load(Ordering::Relaxed);
        if away == 0 {
            AWAY_SINCE_US.store(now.as_micros() as u64 + 1, Ordering::Relaxed);
        }
        let since = Duration::from_micros(if away == 0 { now.as_micros() as u64 } else { away - 1 });
        if !grace_over(since, now) {
            LAST_US.store(now.as_micros() as u64, Ordering::Relaxed);
            return;
        }
        IN_BACKGROUND.store(true, Ordering::Relaxed);
        lower_priority();
        tracing::info!(fps = rate, "Kozaku background mode: another window is in front; the game slows down");
    }
    let interval = Duration::from_micros(1_000_000 / u64::from(rate));
    let start = epoch();
    let last = Duration::from_micros(LAST_US.load(Ordering::Relaxed));
    let now = start.elapsed();
    if let Some(left) = (last + interval).checked_sub(now) {
        // Never longer than one interval, so focus coming back is felt at once.
        std::thread::sleep(left.min(interval));
    }
    LAST_US.store(start.elapsed().as_micros() as u64, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::{grace_over, parse_fps};
    use std::time::Duration;

    #[test]
    fn short_popups_do_not_slow_the_game() {
        let s = Duration::from_secs(10);
        assert!(!grace_over(s, s));
        assert!(!grace_over(s, s + Duration::from_millis(1499)));
        assert!(grace_over(s, s + Duration::from_millis(1500)));
        assert!(!grace_over(s + Duration::from_secs(1), s));
    }

    #[test]
    fn background_fps_parses() {
        assert_eq!(parse_fps(None), Some(15));
        assert_eq!(parse_fps(Some("")), Some(15));
        assert_eq!(parse_fps(Some("0")), None);
        assert_eq!(parse_fps(Some("OFF")), None);
        assert_eq!(parse_fps(Some("30")), Some(30));
        assert_eq!(parse_fps(Some("1")), Some(5));
        assert_eq!(parse_fps(Some("500")), Some(60));
        assert_eq!(parse_fps(Some("junk")), Some(15));
    }
}
