mod notice;
mod version;

#[cfg(test)]
mod tests;

use std::io::{self, BufReader, IsTerminal};
use std::process::{Command as ProcessCommand, ExitCode, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kalibr_core::git::git_run_with_timeout;
use serde::Serialize;

use crate::Command;
use crate::output::{Envelope, write_err_line, write_json, write_line};

use self::notice::{
    CONSENT_PROMPT_TIMEOUT, InstallMethod, NoticeInput, SubcommandKind, UPDATE_CHECK_TIMEOUT,
    UPDATE_COMMAND_TIMEOUT, current_state_file, detect_install_method, is_notice_context_eligible,
    notice_eligible, prompt_update_consent_with_timeout, read_last_check, updater_path_next_to,
    write_last_check,
};
use self::version::{Version, evaluate_update, parse_ls_remote_tags, parse_version};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateCheckReport {
    pub current: String,
    pub latest: Option<String>,
    pub update_available: bool,
    pub install_method: InstallMethod,
}

struct ResolvedCheck {
    current: Version,
    latest: Option<Version>,
    update_available: bool,
    install_method: InstallMethod,
}

impl ResolvedCheck {
    fn into_report(self) -> UpdateCheckReport {
        UpdateCheckReport {
            current: self.current.to_string(),
            latest: self.latest.map(|v| v.to_string()),
            update_available: self.update_available,
            install_method: self.install_method,
        }
    }
}

pub fn subcommand_kind(cmd: &Command) -> SubcommandKind {
    match cmd {
        Command::Mcp => SubcommandKind::Mcp,
        Command::Update { .. } => SubcommandKind::Update,
        _ => SubcommandKind::Other,
    }
}

fn resolve_tag_source_url() -> String {
    match std::env::var("KALIBR_UPDATE_REPO") {
        Ok(val) if !val.is_empty() => val,
        _ => env!("CARGO_PKG_REPOSITORY").to_string(),
    }
}

fn current_version() -> Result<Version, String> {
    let raw = env!("CARGO_PKG_VERSION");
    parse_version(raw).ok_or_else(|| format!("invalid built-in package version `{raw}`"))
}

fn current_install_method() -> InstallMethod {
    let current_exe = std::env::current_exe().ok();
    detect_install_method(
        current_exe.as_deref(),
        std::env::var_os("CARGO_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

fn fetch_remote_versions(repo_url: &str, timeout: Duration) -> Result<Vec<Version>, String> {
    let run = git_run_with_timeout(
        None,
        &["ls-remote", "--tags", "--refs", "--", repo_url],
        &[("GIT_TERMINAL_PROMPT", "0")],
        timeout,
    )
    .map_err(|err| err.to_string())?;

    if !run.success() {
        return Err(format!(
            "failed to query tags from `{repo_url}`: {}",
            run.diagnostic()
        ));
    }

    Ok(parse_ls_remote_tags(&run.stdout))
}

fn resolve_check(timeout: Duration) -> Result<ResolvedCheck, String> {
    let tag_source_url = resolve_tag_source_url();
    let current = current_version()?;
    let remote = fetch_remote_versions(&tag_source_url, timeout)?;
    let eval = evaluate_update(&current, &remote);
    let install_method = current_install_method();
    Ok(ResolvedCheck {
        current,
        latest: eval.latest,
        update_available: eval.update_available,
        install_method,
    })
}

fn emit_line(to_stderr: bool, text: &str) {
    if to_stderr {
        let _ = write_err_line(text);
    } else {
        let _ = write_line(text);
    }
}

fn stderr_as_stdio() -> Stdio {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        io::stderr()
            .as_fd()
            .try_clone_to_owned()
            .map(Stdio::from)
            .unwrap_or_else(|_| Stdio::null())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        io::stderr()
            .as_handle()
            .try_clone_to_owned()
            .map(Stdio::from)
            .unwrap_or_else(|_| Stdio::null())
    }
}

fn configure_updater_stdio(cmd: &mut ProcessCommand, to_stderr: bool) {
    cmd.stdin(Stdio::inherit());
    cmd.stderr(Stdio::inherit());
    if to_stderr {
        cmd.stdout(stderr_as_stdio());
    } else {
        cmd.stdout(Stdio::inherit());
    }
}

fn execute_update(
    current: &Version,
    latest: Option<&Version>,
    update_available: bool,
    to_stderr: bool,
) -> Result<ExitCode, String> {
    if !update_available {
        let detail = match latest {
            Some(v) => format!("kalibr {current} is up to date (latest: {v})"),
            None => format!("kalibr {current} is up to date (no release tags found)"),
        };
        emit_line(to_stderr, &detail);
        return Ok(ExitCode::SUCCESS);
    }

    let Some(target) = latest else {
        return Ok(ExitCode::SUCCESS);
    };

    let current_exe = std::env::current_exe().ok();
    if let Some(updater_path) = updater_path_next_to(current_exe.as_deref()) {
        return run_updater(&updater_path, target, to_stderr);
    }

    let repo_url = env!("CARGO_PKG_REPOSITORY");
    emit_line(
        to_stderr,
        &format!("kalibr v{target} is available (current: v{current}); run:"),
    );
    emit_line(
        to_stderr,
        &format!("cargo install --git {repo_url} kalibr --force"),
    );
    Ok(ExitCode::SUCCESS)
}

#[cfg(not(windows))]
fn run_updater(
    updater_path: &std::path::Path,
    target: &Version,
    to_stderr: bool,
) -> Result<ExitCode, String> {
    let mut cmd = ProcessCommand::new(updater_path);
    cmd.arg("--tag").arg(format!("v{target}"));
    configure_updater_stdio(&mut cmd, to_stderr);
    let status = cmd
        .status()
        .map_err(|err| format!("failed to run {}: {err}", updater_path.display()))?;

    if status.success() {
        Ok(ExitCode::SUCCESS)
    } else {
        let code = status
            .code()
            .and_then(|c| u8::try_from(c).ok())
            .filter(|&c| c != 0)
            .unwrap_or(1);
        Ok(ExitCode::from(code))
    }
}

#[cfg(windows)]
fn run_updater(
    updater_path: &std::path::Path,
    target: &Version,
    to_stderr: bool,
) -> Result<ExitCode, String> {
    let mut cmd = ProcessCommand::new(updater_path);
    cmd.arg("--tag").arg(format!("v{target}"));
    configure_updater_stdio(&mut cmd, to_stderr);
    cmd.spawn()
        .map_err(|err| format!("failed to spawn {}: {err}", updater_path.display()))?;

    emit_line(
        to_stderr,
        &format!(
            "update to v{target} continues in {}; exiting so kalibr.exe can be replaced",
            updater_path.display()
        ),
    );
    Ok(ExitCode::SUCCESS)
}

/// Entry point for `kalibr update [--check]`.
pub fn update(json: bool, check: bool) -> Result<ExitCode, String> {
    if json && !check {
        return Err("`--json` is only supported with `kalibr update --check`".to_string());
    }

    let resolved = resolve_check(UPDATE_COMMAND_TIMEOUT)?;
    if check {
        if json {
            let _ = write_json(&Envelope::ok(resolved.into_report()));
        } else {
            let report = resolved.into_report();
            let _ = write_line(&format!(
                "current: {} (install_method: {})",
                report.current,
                report.install_method.as_str()
            ));
            match &report.latest {
                Some(latest) if report.update_available => {
                    let _ = write_line(&format!("latest: {latest} (update available)"));
                }
                Some(latest) => {
                    let _ = write_line(&format!("latest: {latest} (up to date)"));
                }
                None => {
                    let _ = write_line("latest: none (no release tags found)");
                }
            }
        }
        return Ok(ExitCode::SUCCESS);
    }

    execute_update(
        &resolved.current,
        resolved.latest.as_ref(),
        resolved.update_available,
        false,
    )
}

/// Run the consent-based post-command update notice if all eligibility gates pass.
/// Any failure during check, throttling, or updater execution is reported only on stderr (or
/// ignored silently) and never changes stdout or the original command's `ExitCode::SUCCESS`.
pub fn maybe_run_update_notice(command: &Command, json: bool) {
    let ci_set = std::env::var_os("CI").is_some();
    let no_update_check_env = std::env::var("KALIBR_NO_UPDATE_CHECK").ok();
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    let mut input = NoticeInput {
        command_succeeded: true,
        human_mode: !json,
        stdin_is_terminal: io::stdin().is_terminal(),
        stderr_is_terminal: io::stderr().is_terminal(),
        ci_set,
        no_update_check_env: no_update_check_env.as_deref(),
        subcommand: subcommand_kind(command),
        last_check_unix: None,
        now_unix,
    };

    if !is_notice_context_eligible(&input) {
        return;
    }

    let Some(state_file) = current_state_file() else {
        return;
    };
    let Ok(last_check) = read_last_check(&state_file) else {
        return;
    };
    input.last_check_unix = last_check;
    if !notice_eligible(&input) {
        return;
    }

    // Establish 24 h throttling before contacting the remote or prompting.
    if write_last_check(&state_file, now_unix).is_err() {
        return;
    }

    let Ok(resolved) = resolve_check(UPDATE_CHECK_TIMEOUT) else {
        return;
    };
    if !resolved.update_available {
        return;
    }
    let Some(latest) = &resolved.latest else {
        return;
    };

    let accepted = {
        let stderr = io::stderr();
        let mut err = stderr.lock();
        prompt_update_consent_with_timeout(
            BufReader::new(io::stdin()),
            &mut err,
            &resolved.current,
            latest,
            CONSENT_PROMPT_TIMEOUT,
        )
    };
    if !accepted {
        return;
    }

    match execute_update(&resolved.current, Some(latest), true, true) {
        Ok(code) if code == ExitCode::SUCCESS => {}
        Ok(_) => {
            let _ = write_err_line("error: update failed; original command succeeded");
        }
        Err(err) => {
            let _ = write_err_line(&format!("error: {err}"));
        }
    }
}
