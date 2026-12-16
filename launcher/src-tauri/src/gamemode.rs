//! KOZAKU Game mode: closes background apps that take RAM and CPU from the
//! game (screen recorders, game stores, RGB software) when Play starts, and
//! starts them again when the game ends. The game commits most of a 32 GB PC's
//! memory; with too little left at startup it skips ready-made pipelines and
//! builds them while playing, which stutters.

/// Programs closed while playing: the exe the user starts (relaunched after),
/// its helper processes (closed, never relaunched) and arguments for the
/// relaunch so it comes back to the tray.
struct App {
    main: &'static str,
    helpers: &'static [&'static str],
    relaunch_args: &'static [&'static str],
}

const APPS: &[App] = &[
    App { main: "medal.exe", helpers: &["medalencoder.exe"], relaunch_args: &[] },
    App { main: "steam.exe", helpers: &["steamwebhelper.exe", "steamservice.exe"], relaunch_args: &["-silent"] },
    App { main: "epicgameslauncher.exe", helpers: &["epicwebhelper.exe"], relaunch_args: &["-silent"] },
    App { main: "signalrgb.exe", helpers: &[], relaunch_args: &[] },
];

/// What Game mode closed, to start again when the game ends.
#[derive(Default, Debug)]
pub struct Closed {
    relaunch: Vec<(std::path::PathBuf, &'static [&'static str])>,
    names: Vec<String>,
}

impl Closed {
    pub fn names(&self) -> &[String] {
        &self.names
    }
}

fn label(main: &str) -> String {
    match main {
        "medal.exe" => "Medal",
        "steam.exe" => "Steam",
        "epicgameslauncher.exe" => "Epic Games",
        "signalrgb.exe" => "SignalRGB",
        other => other,
    }
    .to_owned()
}

#[cfg(windows)]
mod sys {
    use std::path::PathBuf;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        QueryFullProcessImageNameW, TerminateProcess,
    };

    /// Running processes as (pid, lowercase exe name).
    pub fn processes() -> Vec<(u32, String)> {
        let mut out = Vec::new();
        // SAFETY: a process snapshot read with a correctly sized entry, then closed.
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            if Process32FirstW(snap, &mut entry).is_ok() {
                loop {
                    let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
                    out.push((entry.th32ProcessID, name));
                    if Process32NextW(snap, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        out
    }

    fn open(pid: u32, access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS) -> Option<HANDLE> {
        // SAFETY: plain process open; the caller closes the handle.
        unsafe { OpenProcess(access, false, pid).ok() }
    }

    pub fn path(pid: u32) -> Option<PathBuf> {
        let handle = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: the buffer and its length are passed together; the handle is closed.
        let ok = unsafe {
            let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(handle);
            ok
        };
        ok.then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }

    pub fn end(pid: u32) -> bool {
        let Some(handle) = open(pid, PROCESS_TERMINATE) else { return false };
        // SAFETY: a handle opened for termination, closed after.
        unsafe {
            let ok = TerminateProcess(handle, 0).is_ok();
            let _ = CloseHandle(handle);
            ok
        }
    }
}

/// Closes the listed apps that are running. Steam is asked to shut down
/// itself (it saves its state); the rest are ended.
#[cfg(windows)]
pub fn close_apps() -> Closed {
    let mut closed = Closed::default();
    let running = sys::processes();
    for app in APPS {
        let mains: Vec<u32> = running.iter().filter(|(_, n)| n == app.main).map(|(p, _)| *p).collect();
        if mains.is_empty() {
            continue;
        }
        let Some(path) = mains.iter().find_map(|&p| sys::path(p)) else { continue };
        if app.main == "steam.exe" {
            let _ = std::process::Command::new(&path).arg("-shutdown").spawn();
            // Give Steam up to 15 s to close itself before ending what is left.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while std::time::Instant::now() < deadline
                && sys::processes().iter().any(|(_, n)| n == app.main)
            {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
        for (pid, name) in sys::processes() {
            if name == app.main || app.helpers.contains(&name.as_str()) {
                sys::end(pid);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        // An app Windows will not let us end (run as administrator) is left alone.
        if sys::processes().iter().any(|(_, n)| n == app.main) {
            continue;
        }
        closed.relaunch.push((path, app.relaunch_args));
        closed.names.push(label(app.main));
    }
    closed
}

#[cfg(not(windows))]
pub fn close_apps() -> Closed {
    Closed::default()
}

/// Starts again what [`close_apps`] closed, unless it is already running.
pub fn restore(closed: Closed) {
    #[cfg(windows)]
    let running: Vec<String> = sys::processes().into_iter().map(|(_, n)| n).collect();
    #[cfg(not(windows))]
    let running: Vec<String> = Vec::new();
    for (path, args) in closed.relaunch {
        let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if running.contains(&name) {
            continue;
        }
        let mut cmd = std::process::Command::new(&path);
        cmd.args(args);
        if let Some(dir) = path.parent() {
            cmd.current_dir(dir);
        }
        let _ = cmd.spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_list_is_lowercase_and_labelled() {
        for app in APPS {
            assert_eq!(app.main, app.main.to_ascii_lowercase());
            assert!(app.helpers.iter().all(|h| *h == h.to_ascii_lowercase()));
            assert_ne!(label(app.main), app.main, "every app has a readable name");
        }
    }

    #[test]
    fn nothing_closed_restores_nothing() {
        restore(Closed::default());
    }
}
