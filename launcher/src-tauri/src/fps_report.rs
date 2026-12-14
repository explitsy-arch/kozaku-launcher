//! KOZAKU: "Why is my FPS low?" Reads the last Play session from
//! launcher.log and sums up what the game reported: FPS, freezes and what
//! each freeze waited on. The frontend adds the settings checks.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde::Serialize;

/// Only the end of the log is read: one long session fits easily.
const TAIL_BYTES: u64 = 24 * 1024 * 1024;
/// A frame this long is a freeze the player sees, not a small hitch.
const FREEZE_MS: f64 = 250.0;

#[derive(Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Freeze {
    /// Time of day (UTC) from the log, `HH:MM:SS`.
    pub at: String,
    pub ms: f64,
    /// What the frame waited on most, in plain words.
    pub cause: String,
}

#[derive(Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FpsReport {
    /// A Play session with FPS lines was found.
    pub found: bool,
    pub build: String,
    /// When the session started (UTC, `YYYY-MM-DD HH:MM`).
    pub started: String,
    pub minutes: f64,
    /// FPS the game reported every few seconds (frames it made itself).
    pub median_fps: f64,
    /// The 5% worst of those samples.
    pub low_fps: f64,
    /// Median time the CPU spent preparing a frame, and a whole frame.
    pub prep_ms: f64,
    pub frame_ms: f64,
    pub hitches: u32,
    /// Hitch count by cause, most first.
    pub causes: Vec<(String, u32)>,
    /// The longest freezes, longest first (at most 5).
    pub freezes: Vec<Freeze>,
    /// Draws skipped because their shader was not ready yet (pop-in), per frame at worst.
    pub missing_draws: u32,
    /// The frame rate the game last asked for (its own target), 0 if not logged.
    pub asked_fps: f64,
}

/// Plain words for the slowest part of a hitch frame.
fn cause_name(field: &str) -> &'static str {
    match field {
        "pso_wait_ms" => "shader compiling",
        "gpu_wait_ms" | "thin_wait_ms" | "present_ms" | "frame_wait_ms" => "graphics card",
        "prep_ms" | "pre_prep_ms" => "CPU",
        "reflex_ms" => "frame pacing (Reflex)",
        "heapfeed_ms" | "copies_ms" | "copyback_ms" => "memory streaming",
        "dlssfg_ms" => "frame generation",
        _ => "other",
    }
}

const WAIT_FIELDS: [&str; 12] = [
    "present_ms", "dlssfg_ms", "prep_ms", "pre_prep_ms", "gpu_wait_ms", "thin_wait_ms",
    "reflex_ms", "frame_wait_ms", "heapfeed_ms", "pso_wait_ms", "copies_ms", "copyback_ms",
];

fn field(line: &str, name: &str) -> Option<f64> {
    let mut rest = line;
    while let Some(i) = rest.find(name) {
        let before_ok = i == 0 || rest.as_bytes()[i - 1] == b' ';
        let after = &rest[i + name.len()..];
        if before_ok && after.starts_with('=') {
            let num: String = after[1..].chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
            return num.parse().ok();
        }
        rest = after;
    }
    None
}

/// `[stderr] 2026-12-14T07:52:12.317801Z ...` → (`2026-12-14`, `07:52:12`).
fn stamp(line: &str) -> Option<(&str, &str)> {
    let i = line.find("Z ")?;
    let t = line[..i].rsplit(' ').next()?;
    let (date, time) = t.split_once('T')?;
    Some((date, time.get(..8)?))
}

fn seconds(time: &str) -> Option<f64> {
    let mut p = time.split(':').map(|x| x.parse::<f64>());
    Some(p.next()?.ok()? * 3600.0 + p.next()?.ok()? * 60.0 + p.next()?.ok()?)
}

fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// The report for the newest Play session in `text` (the end of launcher.log)
/// that logged FPS: a session still loading has none yet.
pub fn analyze(text: &str) -> FpsReport {
    let lines: Vec<&str> = text.lines().collect();
    let starts = lines.iter().enumerate().filter(|(_, l)| is_play(l)).map(|(i, _)| i);
    for start in starts.collect::<Vec<_>>().into_iter().rev() {
        let report = session_report(&lines, start);
        if report.found {
            return report;
        }
    }
    FpsReport::default()
}

/// `[launcher] Play • …`, not `[launcher] Play finished` or the like.
fn is_play(line: &str) -> bool {
    line.strip_prefix("[launcher] Play").is_some_and(|rest| !rest.trim_start().starts_with(|c: char| c.is_ascii_alphabetic()))
}

fn session_report(lines: &[&str], start: usize) -> FpsReport {
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.starts_with("[launcher] "))
        .map_or(lines.len(), |i| start + 1 + i);
    let session = &lines[start + 1..end];

    let mut report = FpsReport::default();
    let (mut fps, mut prep, mut frame) = (Vec::new(), Vec::new(), Vec::new());
    let mut causes: Vec<(String, u32)> = Vec::new();
    let (mut first, mut last) = (None, None);
    for line in session {
        if let Some((date, time)) = stamp(line) {
            if first.is_none() {
                report.started = format!("{date} {}", &time[..5]);
                first = seconds(time);
            }
            last = seconds(time);
        }
        if let Some(i) = line.find("VODKA-BUILD-ID:") {
            report.build = line[i + 15..].split(';').next().unwrap_or_default().to_owned();
        }
        if line.contains("larp_gpu::host: ") && line.contains(" ms/frame") {
            let body = &line[line.find("larp_gpu::host: ").unwrap() + 16..];
            let mut words = body.split_whitespace();
            if let (Some(f), Some("fps,"), Some(ms)) = (words.next(), words.next(), words.next()) {
                if let (Ok(f), Ok(ms)) = (f.parse::<f64>(), ms.parse::<f64>()) {
                    fps.push(f);
                    frame.push(ms);
                }
            }
            if let Some(i) = body.find(" ms preparing") {
                let num = body[..i].rsplit('(').next().unwrap_or_default();
                if let Ok(p) = num.trim().parse::<f64>() {
                    prep.push(p);
                }
            }
            if let Some(i) = body.find("dropped per frame: ") {
                let n: String = body[i + 19..].chars().take_while(char::is_ascii_digit).collect();
                report.missing_draws = report.missing_draws.max(n.parse().unwrap_or(0));
            }
        }
        if let Some(i) = line.find("frame interval: asked by the title interval=") {
            let ms: String = line[i + 44..].chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
            if let Ok(ms) = ms.parse::<f64>() {
                if ms > 0.0 {
                    report.asked_fps = 1000.0 / ms;
                }
            }
        }
        if line.contains("hitch: frame interval exceeded") {
            report.hitches += 1;
            let worst = WAIT_FIELDS
                .iter()
                .filter_map(|f| field(line, f).map(|v| (*f, v)))
                .max_by(|a, b| a.1.total_cmp(&b.1));
            let cause = worst.map_or("other", |(f, _)| cause_name(f)).to_owned();
            match causes.iter_mut().find(|(c, _)| *c == cause) {
                Some(entry) => entry.1 += 1,
                None => causes.push((cause.clone(), 1)),
            }
            if let Some(ms) = field(line, "dt_ms").filter(|ms| *ms >= FREEZE_MS) {
                let at = stamp(line).map(|(_, t)| t.to_owned()).unwrap_or_default();
                report.freezes.push(Freeze { at, ms, cause });
            }
        }
    }
    if fps.is_empty() {
        return FpsReport::default();
    }
    report.found = true;
    if let (Some(a), Some(b)) = (first, last) {
        // A session past midnight wraps the clock.
        report.minutes = (if b >= a { b - a } else { b + 86400.0 - a }) / 60.0;
    }
    // Skip loading screens and warm-up: the first samples.
    let steady: Vec<f64> = fps.iter().copied().skip(if fps.len() > 6 { 3 } else { 0 }).collect();
    let mut sorted = steady.clone();
    report.median_fps = median(&mut sorted);
    report.low_fps = sorted[sorted.len() * 5 / 100];
    report.prep_ms = median(&mut prep);
    report.frame_ms = median(&mut frame);
    causes.sort_by(|a, b| b.1.cmp(&a.1));
    report.causes = causes;
    report.freezes.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    report.freezes.truncate(5);
    report
}

/// Reads the end of `log` and reports its last Play session.
pub fn report(log: &Path) -> std::io::Result<FpsReport> {
    let mut file = File::open(log)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(analyze(&String::from_utf8_lossy(&bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
[launcher] Play • C:\\Vodka\\vodka.exe
[stderr] 2026-12-14T07:31:17.867538Z  INFO vodka: vodka build build=\"VODKA-BUILD-ID:8da57c22a2b3-20261213184741;\"
[stderr] 2026-12-14T07:31:38.000000Z  INFO larp_gpu::frame: frame interval: asked by the title interval=33.333ms asked_us=33333
[stderr] 2026-12-14T07:31:40.000000Z  INFO larp_gpu::host: 20.0 fps, 50.0 ms/frame (9.0 ms preparing: copies 0.0 ms 0.2 MB), 69 draws/frame; dropped per frame: 12 without a host pipeline (3 being made), 0 indirect executions
[stderr] 2026-12-14T07:31:45.000000Z  INFO larp_gpu::host: 32.0 fps, 31.0 ms/frame (2.4 ms preparing: copies 0.0 ms 0.2 MB), 69 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions
[stderr] 2026-12-14T07:41:45.000000Z  INFO larp_gpu::host: 33.0 fps, 30.0 ms/frame (2.5 ms preparing: copies 0.0 ms 0.2 MB), 69 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions
[stderr] 2026-12-14T07:51:25.849672Z  WARN larp_gpu::host: hitch: frame interval exceeded threshold dt_ms=4779.4 present_ms=0.1 dlssfg_ms=0.1 prep_ms=11.5 pre_prep_ms=0.3 gpu_wait_ms=0.0 thin_wait_ms=16.7 reflex_ms=4.3 frame_wait_ms=0.0 heapfeed_ms=1.0 pso_wait_ms=4700.0 copies_ms=0.0
[stderr] 2026-12-14T07:55:16.131234Z  WARN larp_gpu::host: hitch: frame interval exceeded threshold dt_ms=68.6 present_ms=0.1 dlssfg_ms=0.1 prep_ms=11.5 pre_prep_ms=0.3 gpu_wait_ms=0.0 thin_wait_ms=16.7 reflex_ms=34.3 frame_wait_ms=0.0 heapfeed_ms=1.0 pso_wait_ms=0.0 copies_ms=0.0
[launcher] Prepare Shaders • C:\\Vodka\\vodka.exe
[stderr] 2026-12-14T08:00:00.000000Z  INFO larp_gpu::host: 99.0 fps, 10.0 ms/frame (1.0 ms preparing: copies 0.0 ms 0.2 MB), 1 draws/frame
[launcher] Play • C:\\Vodka\\vodka.exe
[stderr] 2026-12-14T08:09:08.225114Z  INFO larp_hle::apu: still loading
";

    #[test]
    fn last_play_session_only() {
        let r = analyze(LOG);
        assert!(r.found);
        assert_eq!(r.build, "8da57c22a2b3-20261213184741");
        assert_eq!(r.started, "2026-12-14 07:31");
        assert!((r.minutes - 23.97).abs() < 0.1, "{}", r.minutes);
        assert_eq!(r.median_fps, 32.0);
        assert_eq!(r.frame_ms, 31.0);
        assert_eq!(r.prep_ms, 2.5);
        assert_eq!(r.hitches, 2);
        assert_eq!(r.missing_draws, 12);
        assert!((r.asked_fps - 30.0).abs() < 0.01, "{}", r.asked_fps);
        assert_eq!(r.freezes, vec![Freeze { at: "07:51:25".into(), ms: 4779.4, cause: "shader compiling".into() }]);
        assert_eq!(r.causes, vec![("shader compiling".into(), 1), ("frame pacing (Reflex)".into(), 1)]);
    }

    #[test]
    fn no_session() {
        assert!(!analyze("[launcher] Prepare Shaders • x\n").found);
        assert!(!analyze("").found);
    }
}

#[cfg(test)]
mod real_log {
    /// Prints the report for a real log: `KOZAKU_REAL_LOG=path cargo test real_log -- --nocapture`.
    #[test]
    fn real_log() {
        let Ok(path) = std::env::var("KOZAKU_REAL_LOG") else { return };
        println!("{:#?}", super::report(std::path::Path::new(&path)).unwrap());
    }
}
