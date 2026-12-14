//! KOZAKU: warm-up. While the launcher is open, read the files the game opens
//! on every start once, at background priority, so Windows already holds them
//! in memory when Play is pressed. The first start after a break otherwise
//! spends up to ~25 s reading vodka.exe, its DLLs and add-ons from disk (and
//! having them scanned), against ~3 s on a quick restart.
//!
//! The big caches (VODKA's shader and pipeline caches, the driver's 16 GB
//! file) are left alone: they are far larger than what one start reads.

use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

use serde::Serialize;

use crate::config::Config;

/// Most bytes one warm-up reads.
const MOST_BYTES: u64 = 3 << 30;
/// Files larger than this are skipped (big caches and installers).
const LARGEST_FILE: u64 = 600 << 20;
/// Free memory to leave after the warm-up.
const KEEP_FREE: u64 = 6 << 30;

static RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Warmup {
    pub files: usize,
    pub bytes: u64,
    pub ms: u64,
    /// Why nothing was read, when nothing was.
    pub skipped: Option<String>,
}

/// Folders beside vodka.exe the game never reads.
fn skip_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with('_') || matches!(lower.as_str(), "linux" | "licenses" | "phone-media-cache" | "logs")
}

/// Files beside vodka.exe the game never reads.
fn skip_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("kozaku-launcher")
        || lower.starts_with("vodka-launcher")
        || lower.contains("-old-")
        || lower.contains("-locked-")
        || lower.ends_with(".log")
        || lower.contains(".log")
        || lower.ends_with(".zip")
        || lower.ends_with(".md")
        || lower.ends_with(".txt")
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, u64)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if depth < 4 && !skip_dir(&name) {
                walk(&path, depth + 1, out);
            }
        } else if !skip_file(&name) && meta.len() <= LARGEST_FILE {
            out.push((path, meta.len()));
        }
    }
}

fn files_in(dir: &Path, out: &mut Vec<(PathBuf, u64)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if let Ok(meta) = entry.metadata()
            && meta.is_file()
            && meta.len() <= LARGEST_FILE
        {
            out.push((entry.path(), meta.len()));
        }
    }
}

/// What to read, in order: vodka.exe and what sits beside it, the game's own
/// exe, the cache's small index files and DirectStorage cache, then the
/// driver's small shader-cache files.
pub fn targets(config: &Config) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    if let Some(install) = config.paths.larp_exe.parent() {
        walk(install, 0, &mut out);
    }
    if let Ok(dir) = std::fs::read_dir(&config.paths.game_dir) {
        for entry in dir.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with("game_") && name.ends_with(".exe")
                && let Ok(meta) = entry.metadata()
                && meta.len() <= LARGEST_FILE
            {
                out.push((entry.path(), meta.len()));
            }
        }
    }
    let cache = &config.paths.cache_dir;
    files_in(&cache.join("pipelines"), &mut out);
    let mut dstorage = Vec::new();
    walk(&cache.join("dstorage"), 0, &mut dstorage);
    out.extend(dstorage);
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        files_in(&PathBuf::from(local).join("NVIDIA").join("DXCache"), &mut out);
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    let mut total = 0u64;
    out.retain(|(_, len)| {
        total += len;
        total <= MOST_BYTES
    });
    out
}

#[cfg(windows)]
fn free_memory() -> Option<u64> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `status` is sized and writable.
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    Some(status.ullAvailPhys)
}

#[cfg(not(windows))]
fn free_memory() -> Option<u64> {
    None
}

/// Background priority lowers this thread's CPU and disk priority, so the
/// warm-up never competes with anything the user is doing.
#[cfg(windows)]
fn background(on: bool) {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
    };
    let mode = if on { THREAD_MODE_BACKGROUND_BEGIN } else { THREAD_MODE_BACKGROUND_END };
    // SAFETY: the pseudo-handle of the calling thread.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), mode) };
}

#[cfg(not(windows))]
fn background(_: bool) {}

pub fn run(config: &Config) -> Warmup {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Warmup { skipped: Some("already running".into()), ..Default::default() };
    }
    let started = Instant::now();
    let list = targets(config);
    let needed: u64 = list.iter().map(|(_, len)| len).sum();
    let mut report = Warmup::default();
    if let Some(free) = free_memory()
        && free < needed + KEEP_FREE
    {
        report.skipped = Some(format!("not enough free memory ({} MB free)", free >> 20));
    } else {
        background(true);
        let mut buf = vec![0u8; 1 << 20];
        for (path, _) in &list {
            let Ok(mut file) = File::open(path) else { continue };
            let mut read = 0u64;
            while let Ok(n) = file.read(&mut buf) {
                if n == 0 {
                    break;
                }
                read += n as u64;
            }
            report.files += 1;
            report.bytes += read;
        }
        background(false);
    }
    report.ms = started.elapsed().as_millis() as u64;
    RUNNING.store(false, Ordering::SeqCst);
    report
}

#[tauri::command]
pub async fn kozaku_warmup(config: Config) -> Result<Warmup, String> {
    tauri::async_runtime::spawn_blocking(move || run(&config)).await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_copies_logs_and_backups_are_not_warmed() {
        for name in ["Kozaku-Launcher.exe", "Kozaku-Launcher-old-092437.exe", "vodka-locked-1.exe", "ReShade.log1", "notes.txt", "x.zip"] {
            assert!(skip_file(name), "{name}");
        }
        for name in ["vodka.exe", "dxgi.dll", "gitc-uplift.addon64", "2dc364df5d3278b8.compute.cbvs"] {
            assert!(!skip_file(name), "{name}");
        }
        assert!(skip_dir("_kozaku_downloads") && skip_dir("linux") && !skip_dir("dlss"));
    }

    #[test]
    fn warms_files_beside_vodka_and_the_game_exe_within_the_cap() {
        let temp = tempfile::tempdir().unwrap();
        let install = temp.path().join("Vodka");
        let game = temp.path().join("game");
        std::fs::create_dir_all(install.join("dlss")).unwrap();
        std::fs::create_dir_all(install.join("_kozaku_downloads")).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        for p in [install.join("vodka.exe"), install.join("dlss/nvngx_dlss.dll"), install.join("_kozaku_downloads/big.zip"),
            install.join("Kozaku-Launcher.exe"), game.join("game_scarlett_master.exe"), game.join("other.exe")] {
            std::fs::write(p, b"x").unwrap();
        }
        let mut config = Config::default();
        config.paths.larp_exe = install.join("vodka.exe");
        config.paths.game_dir = game.clone();
        config.paths.cache_dir = temp.path().join("cache");
        let names: Vec<String> = targets(&config)
            .into_iter()
            .filter_map(|(p, _)| p.strip_prefix(temp.path()).ok().map(|p| p.to_string_lossy().replace('\\', "/")))
            .collect();
        assert_eq!(names, ["Vodka/dlss/nvngx_dlss.dll", "Vodka/vodka.exe", "game/game_scarlett_master.exe"]);
        let report = run(&config);
        assert!(report.skipped.is_some() || report.files >= 3, "{report:?}");
    }
}
