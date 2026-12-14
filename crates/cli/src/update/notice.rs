use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use serde::Serialize;

use super::version::Version;

pub const UPDATE_CHECK_INTERVAL_SECS: u64 = 86_400;
pub const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(3);
pub const UPDATE_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
pub const CONSENT_PROMPT_TIMEOUT: Duration = Duration::from_secs(30);
pub const STATE_FILE_NAME: &str = "last-update-check";

static NEXT_STATE_TMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallMethod {
    Installer,
    Cargo,
    Unknown,
}

impl InstallMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Installer => "installer",
            Self::Cargo => "cargo",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubcommandKind {
    Other,
    Mcp,
    Update,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoticeInput<'a> {
    pub command_succeeded: bool,
    pub human_mode: bool,
    pub stdin_is_terminal: bool,
    pub stderr_is_terminal: bool,
    pub ci_set: bool,
    pub no_update_check_env: Option<&'a str>,
    pub subcommand: SubcommandKind,
    pub last_check_unix: Option<u64>,
    pub now_unix: u64,
}

fn is_opt_out_set(no_update_check_env: Option<&str>) -> bool {
    no_update_check_env
        .is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
}

/// Pure context check before touching the filesystem or network.
pub fn is_notice_context_eligible(input: &NoticeInput<'_>) -> bool {
    input.command_succeeded
        && input.human_mode
        && input.stdin_is_terminal
        && input.stderr_is_terminal
        && input.subcommand == SubcommandKind::Other
        && !input.ci_set
        && !is_opt_out_set(input.no_update_check_env)
}

/// Whether at least 24 hours have elapsed since `last_check_unix` (or no check was recorded).
pub fn is_check_due(last_check_unix: Option<u64>, now_unix: u64) -> bool {
    match last_check_unix {
        None => true,
        Some(last) => now_unix.saturating_sub(last) >= UPDATE_CHECK_INTERVAL_SECS,
    }
}

/// Full pure eligibility check for the post-command update notice.
pub fn notice_eligible(input: &NoticeInput<'_>) -> bool {
    is_notice_context_eligible(input) && is_check_due(input.last_check_unix, input.now_unix)
}

/// Resolve the per-user state directory from environment variables.
pub fn state_dir_from_env(
    is_windows: bool,
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
    appdata: Option<&OsStr>,
) -> Option<PathBuf> {
    if is_windows {
        return appdata
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join("kalibr"));
    }
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("kalibr"));
    }
    home.filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join(".config").join("kalibr"))
}

pub fn current_state_file() -> Option<PathBuf> {
    let dir = state_dir_from_env(
        cfg!(windows),
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("APPDATA").as_deref(),
    )?;
    Some(dir.join(STATE_FILE_NAME))
}

pub fn parse_timestamp(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok()
}

pub fn format_timestamp(now_unix: u64) -> String {
    format!("{now_unix}\n")
}

/// Read the last-check timestamp, returning `Ok(None)` only when the file does not exist.
/// Symlinks, non-regular files, permission errors, and malformed contents return `Err`.
pub fn read_last_check(path: &Path) -> io::Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(io::Error::other(
                    "update-check state path is not a regular file",
                ));
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    }
    let raw = fs::read_to_string(path)?;
    let ts = parse_timestamp(&raw).ok_or_else(|| {
        io::Error::new(
            ErrorKind::InvalidData,
            "invalid update-check timestamp in state file",
        )
    })?;
    Ok(Some(ts))
}

/// Write the last-check timestamp safely, refusing symlinks and using `create_new` on a unique
/// temporary file before renaming into place.
pub fn write_last_check(path: &Path, now_unix: u64) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "state file path has no parent directory",
        ));
    };
    fs::create_dir_all(parent)?;
    if fs::symlink_metadata(parent)?.file_type().is_symlink() {
        return Err(io::Error::other(
            "refusing to write update-check state into a symlinked directory",
        ));
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
            return Err(io::Error::other(
                "refusing to overwrite non-regular update-check state path",
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let (tmp_path, mut file) = loop {
        let seq = NEXT_STATE_TMP.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(
            ".{STATE_FILE_NAME}.{}.{seq}.tmp",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    };

    let write_res = file
        .write_all(format_timestamp(now_unix).as_bytes())
        .and_then(|()| file.flush());
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

pub const fn updater_filename() -> &'static str {
    if cfg!(windows) {
        "kalibr-update.exe"
    } else {
        "kalibr-update"
    }
}

/// Locate the updater binary in the canonical directory of `current_exe`, accepting it only if
/// it is a regular file (never a symlink).
pub fn updater_path_next_to(current_exe: Option<&Path>) -> Option<PathBuf> {
    let canonical_exe = fs::canonicalize(current_exe?).ok()?;
    let parent = canonical_exe.parent()?;
    let candidate = parent.join(updater_filename());
    let meta = fs::symlink_metadata(&candidate).ok()?;
    (meta.file_type().is_file() && !meta.file_type().is_symlink()).then_some(candidate)
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

pub fn detect_install_method(
    current_exe: Option<&Path>,
    cargo_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> InstallMethod {
    if updater_path_next_to(current_exe).is_some() {
        return InstallMethod::Installer;
    }
    let canonical_exe = current_exe.and_then(|p| fs::canonicalize(p).ok());
    let exe_dir = canonical_exe
        .as_deref()
        .and_then(Path::parent)
        .or_else(|| current_exe.and_then(Path::parent));
    let Some(exe_dir) = exe_dir else {
        return InstallMethod::Unknown;
    };
    let cargo_bin = cargo_home
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join("bin"))
        .or_else(|| {
            home.filter(|v| !v.is_empty())
                .map(|v| PathBuf::from(v).join(".cargo").join("bin"))
        });
    if let Some(bin_dir) = cargo_bin
        && paths_match(exe_dir, &bin_dir)
    {
        return InstallMethod::Cargo;
    }
    InstallMethod::Unknown
}

/// Print one line on `err` offering the update and wait up to `timeout` for a line from `reader`.
/// Returns `true` only when the user answers `y`/`Y`; on EOF, error, or timeout, returns `false`.
pub fn prompt_update_consent_with_timeout<R: BufRead + Send + 'static>(
    mut reader: R,
    err: &mut impl Write,
    current: &Version,
    latest: &Version,
    timeout: Duration,
) -> bool {
    if write!(
        err,
        "kalibr v{latest} is available (current: v{current}). Update now? [y/N] "
    )
    .is_err()
        || err.flush().is_err()
    {
        return false;
    }

    let (tx, rx) = mpsc::channel();
    let spawn_res = std::thread::Builder::new()
        .name("kalibr-update-prompt".to_string())
        .spawn(move || {
            let mut answer = String::new();
            let accepted =
                reader.read_line(&mut answer).is_ok() && matches!(answer.trim(), "y" | "Y");
            let _ = tx.send(accepted);
        });
    if spawn_res.is_err() {
        return false;
    }

    rx.recv_timeout(timeout).unwrap_or(false)
}
