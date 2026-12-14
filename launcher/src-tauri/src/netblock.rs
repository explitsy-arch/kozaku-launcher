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

/// The PowerShell that removes Kozaku's rules and, with `block`, adds them again.
fn script(programs: &[PathBuf], block: bool) -> String {
    let mut s = format!("Get-NetFirewallRule -DisplayName '{PREFIX}*' -ErrorAction SilentlyContinue | Remove-NetFirewallRule;");
    if block {
        for program in programs {
            let name = program.file_name().and_then(|n| n.to_str()).unwrap_or("game").replace('\'', "''");
            for direction in ["Outbound", "Inbound"] {
                s.push_str(&format!(
                    " New-NetFirewallRule -DisplayName '{PREFIX}{name} ({direction})' -Direction {direction} -Program {} -Action Block -Profile Any | Out-Null;",
                    quote(program)
                ));
            }
        }
    }
    s
}

/// Whether Kozaku's block rules are in place.
pub fn status() -> bool {
    command("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("@(Get-NetFirewallRule -DisplayName '{PREFIX}*' -ErrorAction SilentlyContinue).Count"),
        ])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u32>().ok())
        .is_some_and(|n| n > 0)
}

/// Adds (`block`) or removes the rules, asking for administrator approval.
pub fn set(config: &Config, block: bool) -> Result<String> {
    let programs = programs(config);
    if block && !config.paths.larp_exe.is_file() {
        bail!("vodka.exe was not found, so there is nothing to block.");
    }
    elevated_powershell(&script(&programs, block))?;
    if status() != block {
        bail!("Windows did not change the firewall rules.");
    }
    let names: Vec<String> = programs
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    Ok(if block {
        format!("Blocked from the internet: {}.", names.join(", "))
    } else {
        "The game can use the internet again.".into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_blocks_both_directions() {
        let s = script(&[PathBuf::from(r"C:\Vodka\vodka.exe"), PathBuf::from(r"C:\it's\game_scarlett_master.exe")], true);
        assert!(s.starts_with("Get-NetFirewallRule -DisplayName 'Kozaku: block internet - *'"));
        assert!(s.contains(r"-Program 'C:\Vodka\vodka.exe' -Action Block"));
        assert!(s.contains(r"-Program 'C:\it''s\game_scarlett_master.exe'"));
        assert_eq!(s.matches("New-NetFirewallRule").count(), 4);
        assert!(!script(&[PathBuf::from(r"C:\Vodka\vodka.exe")], false).contains("New-NetFirewallRule"));
    }
}
