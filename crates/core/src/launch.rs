use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::constants::RIMWORLD_STEAM_APP_ID;
use crate::error::{Error, Result};

pub const STEAM_RUN_URL: &str = "steam://run/294100";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchKind {
    Executable(PathBuf),
    SteamProtocol,
}

/// Prefer a local RimWorld executable; fall back to `steam://run/294100`.
/// `config_dir` is the Config folder rimdeck saved to; when it is not the game's default
/// (`default_config`), the exe gets `-savedatafolder=` its parent, as RimWorld reads
/// `<save data folder>/Config`.
pub fn launch_game(
    game_install: &Path,
    config_dir: &Path,
    default_config: Option<&Path>,
) -> Result<LaunchKind> {
    let save_data = save_data_folder(config_dir, default_config)?;
    if let Some(exe) = find_executable(game_install) {
        spawn_executable(&exe, game_install, save_data.as_deref())?;
        return Ok(LaunchKind::Executable(exe));
    }
    if save_data.is_some() {
        return Err(Error::Launch(
            "no RimWorld exe in the game install, and Steam can't be pointed at a custom Config dir"
                .into(),
        ));
    }
    open_url(STEAM_RUN_URL)?;
    Ok(LaunchKind::SteamProtocol)
}

/// The `-savedatafolder` for a custom Config dir; None when it is the game's default.
fn save_data_folder(config_dir: &Path, default_config: Option<&Path>) -> Result<Option<PathBuf>> {
    if config_dir.as_os_str().is_empty() || default_config.is_none_or(|d| d == config_dir) {
        return Ok(None);
    }
    // The game starts in its install folder, so a relative path must be resolved here first.
    let config_dir = std::path::absolute(config_dir)?;
    match config_dir.parent() {
        Some(parent) if is_game_config_dir(&config_dir, parent) => Ok(Some(parent.to_path_buf())),
        _ => Err(Error::Launch(
            "RimWorld only reads a custom Config dir from a folder named Config".into(),
        )),
    }
}

pub fn find_executable(game_install: &Path) -> Option<PathBuf> {
    if !game_install.is_dir() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        let app = game_install.join("RimWorldMac.app");
        if app.is_dir() {
            return Some(app);
        }
    }
    for name in [
        "RimWorldWin64.exe",
        "RimWorldWin.exe",
        "RimWorld.exe",
        "RimWorldLinux",
    ] {
        let candidate = game_install.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// The game reads `<parent>/Config`: true when that is `config_dir`, by name or, on a
/// case-insensitive folder (usual on Windows and macOS), as the same folder under another case.
fn is_game_config_dir(config_dir: &Path, parent: &Path) -> bool {
    if config_dir.file_name().is_some_and(|n| n == "Config") {
        return true;
    }
    let game_reads = parent.join("Config");
    #[cfg(unix)]
    let id = |p: &Path| {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
    };
    // Windows resolves both to the on-disk names, so a case-sensitive folder holding both differs.
    #[cfg(not(unix))]
    let id = |p: &Path| std::fs::canonicalize(p).ok();
    id(config_dir).is_some() && id(config_dir) == id(&game_reads)
}

fn spawn_executable(exe: &Path, game_install: &Path, save_data: Option<&Path>) -> Result<()> {
    let save_arg = save_data.map(|p| format!("-savedatafolder={}", p.display()));
    #[cfg(target_os = "macos")]
    {
        if exe.extension().and_then(|e| e.to_str()) == Some("app") || exe.is_dir() {
            let mut cmd = Command::new("open");
            cmd.arg(exe);
            if let Some(arg) = &save_arg {
                cmd.arg("--args").arg(arg);
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd.spawn().map_err(|e| Error::Launch(e.to_string()))?;
            return Ok(());
        }
    }

    let mut cmd = Command::new(exe);
    cmd.args(&save_arg)
        .current_dir(game_install)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x00000008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn().map_err(|e| Error::Launch(e.to_string()))?;
    Ok(())
}

/// Hand a URL (`steam://...`, `https://...`) to the OS default handler.
pub fn open_url(url: &str) -> Result<()> {
    debug_assert_eq!(
        STEAM_RUN_URL,
        format!("steam://run/{RIMWORLD_STEAM_APP_ID}")
    );
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("cmd")
            .args(["/C", "start", "", url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // The release GUI has no console, so cmd would otherwise flash one.
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| Error::Launch(e.to_string()))?;
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::Launch(e.to_string()))?;
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::Launch(e.to_string()))?;
    }

    Ok(())
}

/// Put `rimdeck.lnk` pointing at `target` in a Windows shell folder: `"Programs"` (the Start
/// menu, which Windows search indexes) or `"Desktop"`. Returns the shortcut's path.
#[cfg(windows)]
pub fn create_shortcut(folder: &str, target: &Path) -> Result<PathBuf> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // GetFolderPath follows OneDrive-redirected desktops.
    const SCRIPT: &str = "$ErrorActionPreference = 'Stop'
$p = Join-Path ([Environment]::GetFolderPath($env:RIMDECK_FOLDER)) 'rimdeck.lnk'
$s = (New-Object -ComObject WScript.Shell).CreateShortcut($p)
$s.TargetPath = $env:RIMDECK_TARGET
$s.WorkingDirectory = Split-Path $env:RIMDECK_TARGET
$s.Save()
$p";
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        // Paths go in through the environment so no quoting can break the script.
        .env("RIMDECK_FOLDER", folder)
        .env("RIMDECK_TARGET", target)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(std::io::Error::other(err.trim().to_string()).into());
    }
    Ok(PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_win64_exe() {
        let dir = std::env::temp_dir().join(format!("rimdeck-launch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("RimWorldWin64.exe");
        fs::write(&exe, b"").unwrap();
        assert_eq!(find_executable(&dir).as_deref(), Some(exe.as_path()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lowercase_config_counts_only_when_the_game_would_open_it() {
        let dir = std::env::temp_dir().join(format!("rimdeck-cfgcase-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let lower = dir.join("config");
        fs::create_dir_all(&lower).unwrap();
        // Does `<dir>/Config` open the same folder? Depends on the filesystem's case rules.
        let insensitive = dir.join("Config").is_dir();
        assert_eq!(is_game_config_dir(&lower, &dir), insensitive);
        assert!(!is_game_config_dir(&dir.join("missing"), &dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_config_dir_becomes_save_data_folder() {
        let default = Path::new("C:/Users/x/LocalLow/RimWorld/Config");
        assert_eq!(save_data_folder(default, Some(default)).unwrap(), None);
        assert_eq!(
            save_data_folder(Path::new(""), Some(default)).unwrap(),
            None
        );
        assert_eq!(
            save_data_folder(Path::new("D:/Rim2/Config"), Some(default)).unwrap(),
            Some(PathBuf::from("D:/Rim2"))
        );
        assert!(save_data_folder(Path::new("D:/Rim2/Settings"), Some(default)).is_err());
        let relative = save_data_folder(Path::new("Rim3/Config"), Some(default)).unwrap();
        assert_eq!(
            relative,
            Some(std::env::current_dir().unwrap().join("Rim3"))
        );
    }

    #[test]
    fn missing_dir_has_no_exe() {
        assert!(find_executable(Path::new("definitely/missing/RimWorld")).is_none());
    }
}
