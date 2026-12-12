//! KOZAKU: the Mods page. Downloads mod releases from GitHub, checks them
//! against the release's SHA-256 list when it has one, unpacks them and runs
//! the mod's own installer in a console window, so the mod's own backups and
//! conflict checks apply. Custom repositories are only downloaded and
//! unpacked; nothing from them runs by itself.

use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

const DOWNLOADS: &str = "_kozaku_downloads";
const MAX_ZIP: u64 = 512 * 1024 * 1024;

struct ModDef {
    id: &'static str,
    name: &'static str,
    repo: &'static str,
    description: &'static str,
    menu_key: &'static str,
    /// The release asset whose name ends with this (case ignored).
    asset_suffix: &'static str,
    /// The installer to run from the unpacked zip.
    installer: &'static str,
    /// Pass vodka.exe to the installer so it skips its own search.
    pass_exe: bool,
}

const CATALOG: &[ModDef] = &[
    ModDef {
        id: "kerosene",
        name: "Kerosene",
        repo: "ACDevkit/Kerosene",
        description: "Story-mode mod menu and trainer: player, vehicles, wardrobe, teleports, spawner and addons. Installs the ViceHook loader beside vodka.exe.",
        menu_key: "F4",
        asset_suffix: "-larp.zip",
        installer: "install.bat",
        pass_exe: true,
    },
    ModDef {
        id: "menyoo",
        name: "Menyoo DX12",
        repo: "joeplenty/menyoo-dx12",
        description: "DirectX 12 overlay, trainer and co-op menu with spooner, vehicle mods and plugins.",
        menu_key: "F7",
        asset_suffix: "-windows-x64.zip",
        installer: "Install-Menyoo.cmd",
        pass_exe: false,
    },
];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModStatus {
    id: String,
    name: String,
    repo: String,
    description: String,
    menu_key: String,
    installed: bool,
    enabled: bool,
    installed_version: Option<String>,
    latest_version: Option<String>,
    latest_date: Option<String>,
    stars: Option<u64>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize, Clone)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
}

#[derive(Deserialize)]
struct RepoInfo {
    stargazers_count: u64,
}

fn client(timeout: Duration) -> Result<Client> {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        .user_agent("Kozaku-Launcher")
        .build()
        .context("Creating HTTP client")
}

/// GitHub answers kept for a while, so opening the Mods page again does not
/// use up the 60 requests an hour GitHub allows without an account.
static GITHUB_CACHE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, String)>>> =
    std::sync::LazyLock::new(Default::default);
const GITHUB_CACHE_FOR: Duration = Duration::from_secs(15 * 60);

/// Forget cached GitHub answers (the Reload button).
pub fn clear_github_cache() {
    GITHUB_CACHE.lock().unwrap().clear();
}

fn github_json<T: for<'de> Deserialize<'de>>(path: &str) -> Result<T> {
    let cached = GITHUB_CACHE.lock().unwrap().get(path).cloned();
    if let Some((at, body)) = &cached
        && at.elapsed() < GITHUB_CACHE_FOR
    {
        return serde_json::from_str(body).context("Reading GitHub's answer");
    }
    match github_fetch(path) {
        Ok(body) => {
            let value = serde_json::from_str(&body).context("Reading GitHub's answer")?;
            GITHUB_CACHE
                .lock()
                .unwrap()
                .insert(path.to_owned(), (std::time::Instant::now(), body));
            Ok(value)
        }
        // Offline or rate limited: an older answer is better than none.
        Err(err) => match cached {
            Some((_, body)) => serde_json::from_str(&body).context("Reading GitHub's answer"),
            None => Err(err),
        },
    }
}

fn github_fetch(path: &str) -> Result<String> {
    let url = format!("https://api.github.com/{path}");
    let response = client(Duration::from_secs(20))?
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .with_context(|| format!("Contacting GitHub ({path})"))?;
    let status = response.status();
    if status.as_u16() == 404 {
        bail!("GitHub has no release for this repository");
    }
    if status.as_u16() == 403 || status.as_u16() == 429 {
        bail!("GitHub rate limit reached. Try again in a few minutes");
    }
    ensure!(status.is_success(), "GitHub returned HTTP {status}");
    response.text().context("Reading GitHub's answer")
}

fn latest(repo: &str) -> Result<Release> {
    github_json(&format!("repos/{repo}/releases/latest"))
}

fn game_dir(larp_exe: &Path) -> Result<PathBuf> {
    ensure!(larp_exe.is_file(), "Choose vodka.exe in Settings first");
    Ok(larp_exe.parent().context("vodka.exe has no folder")?.to_owned())
}

fn def(id: &str) -> Result<&'static ModDef> {
    CATALOG.iter().find(|m| m.id == id).ok_or_else(|| anyhow!("Unknown mod {id}"))
}

fn installed(def: &ModDef, dir: &Path) -> (bool, Option<String>) {
    match def.id {
        "kerosene" => (
            dir.join("mods").join("Kerosene.asi").is_file() || off(&dir.join("mods").join("Kerosene.asi")).is_file(),
            recorded_version(dir, def.id),
        ),
        "menyoo" => {
            let version = fs::read_to_string(dir.join("menyooStuff").join("version.txt"))
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty());
            (version.is_some() || dir.join("menyooStuff").is_dir(), version)
        }
        _ => (false, None),
    }
}

fn record_path(dir: &Path) -> PathBuf {
    dir.join(DOWNLOADS).join("versions.json")
}

fn recorded_version(dir: &Path, id: &str) -> Option<String> {
    let text = fs::read_to_string(record_path(dir)).ok()?;
    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&text).ok()?;
    map.get(id)?.as_str().map(str::to_owned)
}

fn record_version(dir: &Path, id: &str, version: &str) {
    let path = record_path(dir);
    let mut map: serde_json::Map<String, serde_json::Value> = fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    map.insert(id.to_owned(), serde_json::Value::String(version.to_owned()));
    let _ = fs::write(path, serde_json::to_string_pretty(&map).unwrap_or_default());
}

pub fn status(larp_exe: &Path) -> Result<Vec<ModStatus>> {
    let dir = game_dir(larp_exe).ok();
    Ok(CATALOG
        .iter()
        .map(|m| {
            let (is_installed, installed_version) = dir.as_deref().map(|d| installed(m, d)).unwrap_or((false, None));
            let enabled = dir.as_deref().map(|d| switch_file(m.id, d).map(|f| f.is_file()).unwrap_or(true)).unwrap_or(true);
            let (latest_version, latest_date, error) = match latest(m.repo) {
                Ok(r) => (Some(r.tag_name), r.published_at.map(|d| d.chars().take(10).collect()), None),
                Err(e) => (None, None, Some(format!("{e:#}"))),
            };
            let stars = github_json::<RepoInfo>(&format!("repos/{}", m.repo)).ok().map(|r| r.stargazers_count);
            ModStatus {
                id: m.id.to_owned(),
                name: m.name.to_owned(),
                repo: m.repo.to_owned(),
                description: m.description.to_owned(),
                menu_key: m.menu_key.to_owned(),
                installed: is_installed,
                enabled,
                installed_version,
                latest_version,
                latest_date,
                stars,
                error,
            }
        })
        .collect())
}

fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '-' })
        .collect()
}

/// Download `asset` into `<game>\_kozaku_downloads\<folder>`, verify it and
/// unpack it. Returns the unpacked folder.
fn fetch(dir: &Path, release: &Release, asset: &Asset, folder: &str) -> Result<PathBuf> {
    ensure!(asset.size <= MAX_ZIP, "{} is too large ({} bytes)", asset.name, asset.size);
    let url = &asset.browser_download_url;
    ensure!(url.starts_with("https://github.com/"), "Unexpected download address {url}");

    let root = dir.join(DOWNLOADS);
    fs::create_dir_all(&root).context("Creating the downloads folder")?;
    let response = client(Duration::from_secs(600))?
        .get(url)
        .send()
        .with_context(|| format!("Downloading {}", asset.name))?;
    ensure!(response.status().is_success(), "Download returned HTTP {}", response.status());
    let mut bytes = Vec::new();
    response
        .take(MAX_ZIP + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Downloading {}", asset.name))?;
    ensure!(bytes.len() as u64 <= MAX_ZIP, "{} is too large", asset.name);

    // Check against the release's SHA-256 list when it publishes one.
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if let Some(sums) = release
        .assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().contains("sha256") && a.browser_download_url.starts_with("https://github.com/"))
    {
        let text = client(Duration::from_secs(60))?
            .get(&sums.browser_download_url)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.text())
            .context("Downloading the release's SHA-256 list")?;
        let expected = text.lines().find_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let name = parts.next()?.trim_start_matches('*');
            (name.eq_ignore_ascii_case(&asset.name)).then(|| hash.to_ascii_lowercase())
        });
        match expected {
            Some(hash) => ensure!(hash == digest, "{} failed its SHA-256 check. Nothing was installed", asset.name),
            None => bail!("{} is not in the release's SHA-256 list. Nothing was installed", asset.name),
        }
    }

    let target = root.join(sanitize(folder));
    if target.exists() {
        fs::remove_dir_all(&target).with_context(|| format!("Clearing {}", target.display()))?;
    }
    fs::create_dir_all(&target)?;
    if !asset.name.to_ascii_lowercase().ends_with(".zip") {
        // Not a zip (a lone .asi, .dll or .exe): keep the file as it is.
        let out = target.join(sanitize(&asset.name));
        fs::write(&out, &bytes).with_context(|| format!("Writing {}", out.display()))?;
        return Ok(target);
    }
    let mut archive = ZipArchive::new(io::Cursor::new(bytes)).context("Opening the zip")?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else { continue };
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            continue;
        }
        let out = target.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out)?;
        } else {
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut file = fs::File::create(&out).with_context(|| format!("Writing {}", out.display()))?;
            io::copy(&mut entry, &mut file)?;
        }
    }
    Ok(target)
}

/// The shallowest file called `name` under `root`.
fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    let mut level = vec![root.to_owned()];
    for _ in 0..4 {
        let mut next = Vec::new();
        for dir in &level {
            let Ok(entries) = fs::read_dir(dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    next.push(path);
                } else if entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
                    return Some(path);
                }
            }
        }
        level = next;
    }
    None
}

/// Run a .bat/.cmd in its own console window, from its own folder.
fn run_console(script: &Path, title: &str, args: &[&Path]) -> Result<()> {
    let folder = script.parent().context("Installer has no folder")?;
    let mut command = Command::new("cmd.exe");
    command.arg("/c").arg("start").arg(title).arg("/D").arg(folder).arg(script);
    for arg in args {
        command.arg(arg);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // the outer cmd has no window; start opens one
    }
    command.spawn().with_context(|| format!("Starting {}", script.display()))?;
    Ok(())
}

pub fn install(larp_exe: &Path, id: &str) -> Result<String> {
    let m = def(id)?;
    let dir = game_dir(larp_exe)?;

    // Menyoo already installed: its own updater keeps the install mode and saves.
    if m.id == "menyoo" && dir.join("Update-Menyoo.cmd").is_file() {
        run_console(&dir.join("Update-Menyoo.cmd"), "Menyoo DX12 updater", &[])?;
        return Ok("Menyoo's updater opened in a new window. Follow it there.".to_owned());
    }

    let release = latest(m.repo)?;
    let asset = release
        .assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(m.asset_suffix))
        .cloned()
        .ok_or_else(|| anyhow!("The latest {} release has no {} download", m.name, m.asset_suffix))?;
    let folder = fetch(&dir, &release, &asset, &format!("{}-{}", m.id, release.tag_name))?;
    let installer = find_file(&folder, m.installer)
        .ok_or_else(|| anyhow!("{} was downloaded but has no {}", m.name, m.installer))?;
    record_version(&dir, m.id, &release.tag_name);
    let args: Vec<&Path> = if m.pass_exe { vec![larp_exe] } else { vec![] };
    run_console(&installer, &format!("{} installer", m.name), &args)?;
    Ok(format!(
        "{} {} downloaded. Its installer opened in a new window: follow it there, then press {} in game.",
        m.name, release.tag_name, m.menu_key
    ))
}

pub fn uninstall(larp_exe: &Path, id: &str) -> Result<String> {
    let m = def(id)?;
    let dir = game_dir(larp_exe)?;
    match m.id {
        "menyoo" => {
            let script = dir.join("Uninstall-Menyoo.cmd");
            ensure!(script.is_file(), "Uninstall-Menyoo.cmd was not found beside vodka.exe");
            run_console(&script, "Menyoo DX12 uninstaller", &[])?;
            Ok("Menyoo's uninstaller opened in a new window.".to_owned())
        }
        "kerosene" => {
            let mods = dir.join("mods");
            for file in ["Kerosene.asi", "ViceHook.dll"] {
                for path in [mods.join(file), off(&mods.join(file))] {
                    if path.is_file() {
                        fs::remove_file(&path).with_context(|| format!("Removing {}", path.display()))?;
                    }
                }
            }
            if mods.join("Kerosene").is_dir() {
                fs::remove_dir_all(mods.join("Kerosene")).context("Removing mods\\Kerosene")?;
            }
            // Put back the xinput1_4.dll Kerosene's installer replaced, if it kept one.
            let backup = find_file(&dir.join("Kerosene-backup"), "xinput1_4.dll");
            let loader = dir.join("xinput1_4.dll");
            match backup {
                Some(old) => {
                    fs::copy(&old, &loader).context("Restoring the previous xinput1_4.dll")?;
                    Ok("Kerosene removed and your previous xinput1_4.dll restored.".to_owned())
                }
                None => {
                    if loader.is_file() {
                        fs::remove_file(&loader).context("Removing xinput1_4.dll")?;
                    }
                    Ok("Kerosene removed.".to_owned())
                }
            }
        }
        _ => bail!("Unknown mod"),
    }
}

/// Accepts "owner/name" or a github.com link.
fn parse_repo(input: &str) -> Result<String> {
    let text = input.trim().trim_end_matches('/').trim_end_matches(".git");
    let text = text
        .strip_prefix("https://github.com/")
        .or_else(|| text.strip_prefix("http://github.com/"))
        .or_else(|| text.strip_prefix("github.com/"))
        .unwrap_or(text);
    let mut parts = text.split('/');
    let (Some(owner), Some(name)) = (parts.next(), parts.next()) else {
        bail!("Enter a GitHub repository like owner/name");
    };
    let ok = |s: &str| !s.is_empty() && s != "." && s != ".." && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    ensure!(ok(owner) && ok(name), "Enter a GitHub repository like owner/name");
    Ok(format!("{owner}/{name}"))
}

pub fn download_custom(larp_exe: &Path, repo: &str) -> Result<String> {
    let dir = game_dir(larp_exe)?;
    let repo = parse_repo(repo)?;
    let release = latest(&repo)?;
    let asset = release
        .assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(".zip"))
        .or_else(|| {
            release.assets.iter().find(|a| {
                let n = a.name.to_ascii_lowercase();
                [".asi", ".dll", ".exe", ".7z", ".rar"].iter().any(|ext| n.ends_with(ext))
            })
        })
        .cloned()
        .ok_or_else(|| anyhow!("The latest release of {repo} has no download file. Open its page instead"))?;
    let folder = fetch(&dir, &release, &asset, &format!("{}-{}", repo.replace('/', "-"), release.tag_name))?;
    open_folder(&folder)?;
    Ok(format!(
        "{repo} {} downloaded to {}. Nothing was run: read its instructions and install it from that folder.",
        release.tag_name,
        folder.display()
    ))
}

pub fn open_folder(path: &Path) -> Result<()> {
    fs::create_dir_all(path).ok();
    let explorer = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .context("The Windows folder could not be located")?
        .join("explorer.exe");
    Command::new(explorer).arg(path).spawn().context("Opening the folder")?;
    Ok(())
}

pub fn open_mods_folder(larp_exe: &Path) -> Result<()> {
    open_folder(&game_dir(larp_exe)?.join("mods"))
}

#[test]
fn repo_input_forms() {
    assert_eq!(parse_repo("ACDevkit/Kerosene").unwrap(), "ACDevkit/Kerosene");
    assert_eq!(parse_repo("https://github.com/joeplenty/menyoo-dx12/").unwrap(), "joeplenty/menyoo-dx12");
    assert!(parse_repo("../x").is_err());
    assert!(parse_repo("nope").is_err());
}

// ---------------------------------------------------------------------------
// PortWatch catalogue (https://portwatch-vi.xyz/mods/)
// ---------------------------------------------------------------------------

const PORTWATCH_DATA: &str = "https://portwatch-vi.xyz/data/mods.json";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogMod {
    id: String,
    name: String,
    repo: String,
    url: String,
    github: bool,
    category: String,
    lead: String,
    stars: u64,
    likes: u64,
    release: Option<String>,
    updated: Option<String>,
    vodka_yes: u64,
    vodka_votes: u64,
    archived: bool,
}

fn s(v: &serde_json::Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or_default().to_owned()
}

fn n(v: &serde_json::Value, key: &str) -> u64 {
    v.get(key).and_then(|x| x.as_u64()).unwrap_or(0)
}

pub fn portwatch() -> Result<Vec<CatalogMod>> {
    let body = client(Duration::from_secs(30))?
        .get(PORTWATCH_DATA)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.text())
        .context("Loading the PortWatch catalogue")?;
    let data: serde_json::Value = serde_json::from_str(&body).context("Reading the PortWatch catalogue")?;
    let list = data.get("mods").and_then(|m| m.as_array()).context("The PortWatch catalogue has no mods list")?;
    let mut out = Vec::new();
    for m in list {
        if m.get("hidden").and_then(|h| h.as_bool()).unwrap_or(false) {
            continue;
        }
        let repo = s(m, "repo");
        let gh = m.get("gh").filter(|g| g.is_object());
        let url = {
            let explicit = s(m, "repoUrl");
            if !explicit.is_empty() { explicit } else { format!("https://github.com/{repo}") }
        };
        let github = gh.is_some() && url.starts_with("https://github.com/");
        let (vodka_yes, vodka_votes) = m
            .get("works")
            .and_then(|w| w.as_array())
            .and_then(|w| w.iter().find(|x| s(x, "build") == "vodka"))
            .map(|x| (n(x, "yes"), n(x, "n")))
            .unwrap_or((0, 0));
        let lead = gh
            .map(|g| {
                let lead = s(g, "lead");
                if lead.is_empty() { s(g, "description") } else { lead }
            })
            .unwrap_or_default();
        out.push(CatalogMod {
            id: s(m, "id"),
            name: s(m, "name"),
            repo,
            url,
            github,
            category: s(m, "category"),
            lead,
            stars: gh.map(|g| n(g, "stars")).unwrap_or(0),
            likes: n(m, "likes"),
            release: gh
                .and_then(|g| g.get("release"))
                .and_then(|r| r.get("tag"))
                .and_then(|t| t.as_str())
                .map(str::to_owned),
            updated: gh.map(|g| s(g, "pushedAt").chars().take(10).collect()),
            vodka_yes,
            vodka_votes,
            archived: gh.and_then(|g| g.get("archived")).and_then(|a| a.as_bool()).unwrap_or(false),
        });
    }
    Ok(out)
}

/// Open a mod's repository page. Only public code hosts are accepted.
pub fn open_page(url: &str) -> Result<()> {
    ensure!(
        ["https://github.com/", "https://codeberg.org/", "https://gitlab.com/"]
            .iter()
            .any(|host| url.starts_with(host))
            && !url.contains(['"', ' ', '^', '&', '|', '<', '>']),
        "Only GitHub, Codeberg and GitLab pages can be opened"
    );
    let explorer = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .context("The Windows folder could not be located")?
        .join("explorer.exe");
    Command::new(explorer).arg(url).spawn().context("Opening the page in your browser")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// On/off switches. A mod is switched off by renaming the file the game loads
// to "<name>.kozaku-off", and back on by renaming it again. Nothing is deleted.
// ---------------------------------------------------------------------------

const OFF: &str = ".kozaku-off";

fn off(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(OFF);
    PathBuf::from(os)
}

fn has_marker(path: &Path, marker: &[u8]) -> bool {
    fs::read(path).map(|b| b.windows(marker.len()).any(|w| w == marker)).unwrap_or(false)
}

/// The file that makes the game load this mod (whether it is on or off now).
fn switch_file(id: &str, dir: &Path) -> Option<PathBuf> {
    match id {
        "kerosene" => {
            let asi = dir.join("mods").join("Kerosene.asi");
            (asi.is_file() || off(&asi).is_file()).then_some(asi)
        }
        "menyoo" => {
            let mut names = Vec::new();
            if let Ok(text) = fs::read_to_string(dir.join("menyooStuff").join("install_proxy.txt")) {
                let name = text.trim().replace('/', "\\");
                if !name.is_empty() && !name.contains("..") {
                    names.push(name);
                }
            }
            names.extend(["version.dll", "dxgi.dll", "mods\\MenyooDX12.dll", "mods\\menyoo.dll"].map(String::from));
            names.into_iter().map(|n| dir.join(n)).find(|path| {
                let live = if path.is_file() { path.clone() } else { off(path) };
                live.is_file() && has_marker(&live, b"MenyooDX12ProxyMarker")
            })
        }
        _ => None,
    }
}

fn rename_switch(path: &Path, enable: bool) -> Result<()> {
    let (from, to) = if enable { (off(path), path.to_owned()) } else { (path.to_owned(), off(path)) };
    if to.is_file() && !from.is_file() {
        return Ok(()); // already in that state
    }
    ensure!(from.is_file(), "{} was not found", from.display());
    ensure!(!to.exists(), "{} already exists; move it away first", to.display());
    fs::rename(&from, &to).with_context(|| format!("Renaming {}", from.display()))
}

pub fn set_enabled(larp_exe: &Path, id: &str, enable: bool) -> Result<String> {
    let dir = game_dir(larp_exe)?;
    let name = def(id).map(|d| d.name).unwrap_or(id);
    let file = switch_file(id, &dir).ok_or_else(|| anyhow!("{name} is not installed"))?;
    rename_switch(&file, enable)?;
    Ok(format!("{name} turned {}. It takes effect the next time the game starts.", if enable { "on" } else { "off" }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LooseMod {
    file: String,
    enabled: bool,
}

/// Other .asi mods in the mods folder (installed by hand or from the catalogue).
pub fn loose_mods(larp_exe: &Path) -> Result<Vec<LooseMod>> {
    let mods = game_dir(larp_exe)?.join("mods");
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(&mods) else { return Ok(out) };
    for entry in entries.flatten() {
        if !entry.path().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        let (file, enabled) = if let Some(base) = lower.strip_suffix(OFF) {
            (name[..base.len()].to_owned(), false)
        } else {
            (name.clone(), true)
        };
        if file.to_ascii_lowercase().ends_with(".asi") && !file.eq_ignore_ascii_case("Kerosene.asi") {
            out.push(LooseMod { file, enabled });
        }
    }
    out.sort_by_key(|m| m.file.to_ascii_lowercase());
    Ok(out)
}

pub fn set_loose_enabled(larp_exe: &Path, file: &str, enable: bool) -> Result<String> {
    ensure!(
        !file.is_empty()
            && !file.contains(['/', '\\', ':'])
            && file != "."
            && file != ".."
            && file.to_ascii_lowercase().ends_with(".asi"),
        "Not a mod file"
    );
    let path = game_dir(larp_exe)?.join("mods").join(file);
    rename_switch(&path, enable)?;
    Ok(format!("{file} turned {}. It takes effect the next time the game starts.", if enable { "on" } else { "off" }))
}

#[test]
fn switches_rename_and_back() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("Test.asi");
    fs::write(&file, b"x").unwrap();
    rename_switch(&file, false).unwrap();
    assert!(!file.exists() && off(&file).is_file());
    rename_switch(&file, false).unwrap();
    rename_switch(&file, true).unwrap();
    assert!(file.is_file() && !off(&file).exists());
}

/// Folders in `_kozaku_downloads` (one per downloaded mod release).
pub fn downloads(larp_exe: &Path) -> Result<Vec<String>> {
    let root = game_dir(larp_exe)?.join(DOWNLOADS);
    let mut out: Vec<String> = fs::read_dir(&root)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    Ok(out)
}

pub fn open_download(larp_exe: &Path, folder: &str) -> Result<()> {
    ensure!(
        !folder.is_empty() && !folder.contains(['/', '\\', ':']) && folder != "." && folder != "..",
        "Not a download folder"
    );
    let path = game_dir(larp_exe)?.join(DOWNLOADS).join(folder);
    ensure!(path.is_dir(), "{} was not found", path.display());
    open_folder(&path)
}

// ---------------------------------------------------------------------------
// Play without mods: switch every mod off, and later back to how it was.
// ---------------------------------------------------------------------------

fn all_off_record(dir: &Path) -> PathBuf {
    dir.join(DOWNLOADS).join("turned-off-for-safe-mode.json")
}

/// Every switchable mod file that is on now.
fn enabled_switches(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = ["kerosene", "menyoo"]
        .iter()
        .filter_map(|id| switch_file(id, dir))
        .filter(|f| f.is_file())
        .collect();
    if let Ok(entries) = fs::read_dir(dir.join("mods")) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if path.is_file() && name.ends_with(".asi") && name != "kerosene.asi" {
                out.push(path);
            }
        }
    }
    out
}

pub fn safe_mode(larp_exe: &Path, on: bool) -> Result<String> {
    let dir = game_dir(larp_exe)?;
    let record = all_off_record(&dir);
    if on {
        let files = enabled_switches(&dir);
        if files.is_empty() {
            return Ok("No mods are on.".to_owned());
        }
        let mut done: Vec<String> = Vec::new();
        for file in &files {
            rename_switch(file, false)?;
            done.push(file.strip_prefix(&dir).unwrap_or(file).to_string_lossy().into_owned());
        }
        fs::create_dir_all(dir.join(DOWNLOADS)).ok();
        fs::write(&record, serde_json::to_string_pretty(&done)?).context("Saving which mods were turned off")?;
        Ok(format!("{} mod(s) turned off. Use \"Mods back on\" to restore them.", done.len()))
    } else {
        let text = fs::read_to_string(&record).context("No mods were turned off with \"All mods off\"")?;
        let names: Vec<String> = serde_json::from_str(&text).context("Reading which mods were turned off")?;
        let mut restored = 0;
        for name in &names {
            ensure!(!name.contains(".."), "Unexpected entry {name}");
            let path = dir.join(name);
            if off(&path).is_file() {
                rename_switch(&path, true)?;
                restored += 1;
            }
        }
        fs::remove_file(&record).ok();
        Ok(format!("{restored} mod(s) turned back on."))
    }
}

pub fn safe_mode_active(larp_exe: &Path) -> bool {
    game_dir(larp_exe).map(|d| all_off_record(&d).is_file()).unwrap_or(false)
}

#[test]
fn safe_mode_turns_off_and_restores() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir_all(dir.join("mods")).unwrap();
    let exe = dir.join("vodka.exe");
    fs::write(&exe, b"").unwrap();
    fs::write(dir.join("mods").join("A.asi"), b"a").unwrap();
    fs::write(dir.join("mods").join("B.asi"), b"b").unwrap();
    rename_switch(&dir.join("mods").join("B.asi"), false).unwrap(); // already off by the user
    safe_mode(&exe, true).unwrap();
    assert!(off(&dir.join("mods").join("A.asi")).is_file());
    safe_mode(&exe, false).unwrap();
    assert!(dir.join("mods").join("A.asi").is_file());
    assert!(off(&dir.join("mods").join("B.asi")).is_file(), "a mod the user had off stays off");
}
