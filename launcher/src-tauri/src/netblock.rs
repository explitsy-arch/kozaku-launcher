//! KOZAKU: "Block game internet". Windows Firewall rules that stop
//! `vodka.exe` and the game's own exe (`game_*.exe` in the game folder) from
//! reaching the internet, in and out. Adding or removing them needs one
//! administrator approval; reading them does not.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::config::Config;
use crate::pcsetup::elevated_powershell;
use crate::process::command;

const PREFIX: &str = "Kozaku: block internet - ";

/// `vodka.exe` and the game exes the rules cover.
fn programs(config: &Config) -> Vec<PathBuf> {
    let mut list = vec![config.paths.larp_exe.clone()];
    if let Ok(dir) = std::fs::read_dir(&config.paths.game_dir) {
        let mut games: Vec<PathBuf> = dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.to_ascii_lowercase().starts_with("game_"))
            })
            .collect();
        games.sort();
        list.extend(games);
    }
    list
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

/// UDP ports Menyoo DX12 Online Co-Op uses (peers 7788, relays 27016-27020),
/// as the ranges around them that co-op mode still blocks.
const NOT_COOP_UDP: &str = "@('1-7787','7789-27015','27021-65535')";

/// How much the rules block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Off,
    /// Everything, in and out.
    All,
    /// Everything but Menyoo co-op's UDP ports: Rockstar's services (web,
    /// TCP) are blocked, co-op keeps working.
    Coop,
}

/// The PowerShell that removes Kozaku's rules and adds the ones for `mode`.
fn script(programs: &[PathBuf], mode: Mode) -> String {
    let mut s = format!("Get-NetFirewallRule -DisplayName '{PREFIX}*' -ErrorAction SilentlyContinue | Remove-NetFirewallRule;");
    let mut rule = |label: &str, direction: &str, program: &Path, extra: &str| {
        let name = program.file_name().and_then(|n| n.to_str()).unwrap_or("game").replace('\'', "''");
        s.push_str(&format!(
            " New-NetFirewallRule -DisplayName '{PREFIX}{name} ({direction}{label})' -Direction {direction} -Program {}{extra} -Action Block -Profile Any | Out-Null;",
            quote(program)
        ));
    };
    for program in programs {
        for direction in ["Outbound", "Inbound"] {
            match mode {
                Mode::Off => {}
                Mode::All => rule("", direction, program, ""),
                Mode::Coop => {
                    let port = if direction == "Outbound" { "RemotePort" } else { "LocalPort" };
                    rule(", co-op allowed, TCP", direction, program, " -Protocol TCP");
                    rule(", co-op allowed, UDP", direction, program, &format!(" -Protocol UDP -{port} {NOT_COOP_UDP}"));
                }
            }
        }
    }
    s
}

/// Which rules are in place.
pub fn status() -> Mode {
    let names = command("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("Get-NetFirewallRule -DisplayName '{PREFIX}*' -ErrorAction SilentlyContinue | ForEach-Object DisplayName"),
        ])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    if names.trim().is_empty() {
        Mode::Off
    } else if names.contains("co-op allowed") {
        Mode::Coop
    } else {
        Mode::All
    }
}

/// Puts the rules for `mode` in place, asking for administrator approval.
pub fn set(config: &Config, mode: Mode) -> Result<String> {
    let programs = programs(config);
    if mode != Mode::Off && !config.paths.larp_exe.is_file() {
        bail!("vodka.exe was not found, so there is nothing to block.");
    }
    elevated_powershell(&script(&programs, mode))?;
    if status() != mode {
        bail!("Windows did not change the firewall rules.");
    }
    let names: Vec<String> = programs
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    Ok(match mode {
        Mode::Off => "The game can use the internet again.".into(),
        Mode::All => format!("Blocked from the internet: {}.", names.join(", ")),
        Mode::Coop => format!("Blocked from Rockstar and the internet, Menyoo Online Co-Op still allowed: {}.", names.join(", ")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_blocks_both_directions() {
        let programs = [PathBuf::from(r"C:\Vodka\vodka.exe"), PathBuf::from(r"C:\it's\game_scarlett_master.exe")];
        let s = script(&programs, Mode::All);
        assert!(s.starts_with("Get-NetFirewallRule -DisplayName 'Kozaku: block internet - *'"));
        assert!(s.contains(r"-Program 'C:\Vodka\vodka.exe' -Action Block"));
        assert!(s.contains(r"-Program 'C:\it''s\game_scarlett_master.exe'"));
        assert_eq!(s.matches("New-NetFirewallRule").count(), 4);
        assert!(!script(&programs, Mode::Off).contains("New-NetFirewallRule"));
    }

    #[test]
    fn coop_mode_leaves_coop_ports_open() {
        let s = script(&[PathBuf::from(r"C:\Vodka\vodka.exe")], Mode::Coop);
        assert_eq!(s.matches("New-NetFirewallRule").count(), 4);
        assert!(s.contains("(Outbound, co-op allowed, TCP)' -Direction Outbound -Program 'C:\\Vodka\\vodka.exe' -Protocol TCP -Action Block"));
        assert!(s.contains("-Protocol UDP -RemotePort @('1-7787','7789-27015','27021-65535')"));
        assert!(s.contains("-Protocol UDP -LocalPort @('1-7787','7789-27015','27021-65535')"));
    }
}
