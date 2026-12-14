use std::ffi::OsStr;
use std::fs;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::notice::{
    CONSENT_PROMPT_TIMEOUT, InstallMethod, NoticeInput, SubcommandKind, UPDATE_CHECK_INTERVAL_SECS,
    detect_install_method, format_timestamp, is_check_due, notice_eligible, parse_timestamp,
    prompt_update_consent_with_timeout, read_last_check, state_dir_from_env, updater_filename,
    updater_path_next_to, write_last_check,
};
use super::version::{
    PreId, UpdateEvaluation, Version, evaluate_update, parse_ls_remote_tags, parse_release_tag,
    parse_version, select_latest_version,
};

static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

struct LocalTempDir {
    path: PathBuf,
}

impl LocalTempDir {
    fn new(prefix: &str) -> Self {
        loop {
            let seq = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("kalibr-{prefix}-{}-{seq}", std::process::id()));
            if fs::create_dir(&path).is_ok() {
                return Self { path };
            }
        }
    }
}

impl Drop for LocalTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn v(raw: &str) -> Version {
    match parse_version(raw) {
        Some(ver) => ver,
        None => panic!("expected valid semver `{raw}`"),
    }
}

#[test]
fn version_parsing_accepts_valid_and_rejects_invalid_semver() {
    let valid = [
        ("0.0.0", 0, 0, 0, vec![], None),
        ("0.1.0", 0, 1, 0, vec![], None),
        ("12.34.56", 12, 34, 56, vec![], None),
        (
            "0.1.0-rc.2",
            0,
            1,
            0,
            vec![PreId::AlphaNum("rc".to_string()), PreId::Numeric(2)],
            None,
        ),
        (
            "1.0.0-alpha-1.0.01a",
            1,
            0,
            0,
            vec![
                PreId::AlphaNum("alpha-1".to_string()),
                PreId::Numeric(0),
                PreId::AlphaNum("01a".to_string()),
            ],
            None,
        ),
        ("1.0.0+build.1", 1, 0, 0, vec![], Some("build.1")),
        (
            "1.0.0-rc.1+2026.1",
            1,
            0,
            0,
            vec![PreId::AlphaNum("rc".to_string()), PreId::Numeric(1)],
            Some("2026.1"),
        ),
    ];
    for (raw, maj, min, pat, pre, build) in valid {
        let parsed = v(raw);
        assert_eq!(parsed.major, maj, "{raw}");
        assert_eq!(parsed.minor, min, "{raw}");
        assert_eq!(parsed.patch, pat, "{raw}");
        assert_eq!(parsed.pre, pre, "{raw}");
        assert_eq!(parsed.build.as_deref(), build, "{raw}");
        assert_eq!(parsed.to_string(), raw, "{raw}");
    }

    for invalid in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "v1.2.3",
        "01.0.0",
        "1.02.0",
        "1.2.03",
        "1.2.3-",
        "1.2.3-.",
        "1.2.3-01",
        "1.2.3-alpha..1",
        "1.2.3+",
        "1.2.3+a..b",
        "1.2.3-alpha$",
        "-1.0.0",
        "1.2.3-99999999999999999999999999",
    ] {
        assert_eq!(parse_version(invalid), None, "must reject `{invalid}`");
    }
}

#[test]
fn version_ordering_matches_semver_2_0_0_precedence_matrix() {
    // Canonical SemVer 2.0.0 §11 precedence chain plus numeric-vs-alphanumeric edge cases.
    let ordered = [
        "0.1.0-alpha",
        "0.1.0-alpha.1",
        "0.1.0-rc.1",
        "0.1.0-rc.2",
        "0.1.0-rc.10",
        "0.1.0",
        "1.0.0-1",
        "1.0.0-2",
        "1.0.0-10",
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
        "2.0.0",
        "2.1.0",
        "2.1.1",
    ];
    for (i, &raw) in ordered.iter().enumerate() {
        let a = v(raw);
        assert_eq!(a, v(raw));
        for &later in &ordered[i + 1..] {
            let b = v(later);
            assert!(a < b, "expected {a} < {b}");
            assert!(b > a, "expected {b} > {a}");
        }
    }

    // Build metadata is ignored for equality and ordering.
    assert_eq!(v("1.0.0+exp.sha.1"), v("1.0.0+exp.sha.2"));
    assert_eq!(v("1.0.0-rc.1+a"), v("1.0.0-rc.1+b"));
    assert!(v("1.0.0-rc.1+zzz") < v("1.0.0+aaa"));
}

#[test]
fn parse_release_tag_and_ls_remote_tags_filter_non_release_refs() {
    assert_eq!(parse_release_tag("v0.1.0-rc.2"), Some(v("0.1.0-rc.2")));
    assert_eq!(parse_release_tag("0.1.0"), None);
    assert_eq!(parse_release_tag("V0.1.0"), None);
    assert_eq!(parse_release_tag("v1.0"), None);

    let sample = "\
1111111111111111111111111111111111111111\trefs/heads/main
2222222222222222222222222222222222222222\trefs/tags/v0.1.0-rc.1
3333333333333333333333333333333333333333\trefs/tags/v0.1.0-rc.2
4444444444444444444444444444444444444444\trefs/tags/v0.1.0-rc.2^{}
5555555555555555555555555555555555555555\trefs/tags/v0.1.0
6666666666666666666666666666666666666666\trefs/tags/0.9.9
7777777777777777777777777777777777777777\trefs/tags/latest
8888888888888888888888888888888888888888\trefs/tags/v1.0
\n";
    let parsed = parse_ls_remote_tags(sample);
    assert_eq!(parsed, vec![v("0.1.0-rc.1"), v("0.1.0-rc.2"), v("0.1.0")]);
    assert!(parse_ls_remote_tags("").is_empty());
}

#[test]
fn select_latest_and_evaluate_update_respect_prerelease_policy() {
    let remote = vec![v("0.1.0-rc.1"), v("0.1.0"), v("0.2.0-rc.1")];

    // Stable build ignores 0.2.0-rc.1.
    assert_eq!(
        select_latest_version(&v("0.1.0"), &remote),
        Some(v("0.1.0"))
    );
    assert_eq!(
        evaluate_update(&v("0.1.0"), &remote),
        UpdateEvaluation {
            latest: Some(v("0.1.0")),
            update_available: false,
        }
    );

    // Stable build on remote with only prereleases sees no eligible latest version.
    let pre_only = vec![v("0.2.0-rc.1"), v("0.2.0-rc.2")];
    assert_eq!(
        evaluate_update(&v("0.1.0"), &pre_only),
        UpdateEvaluation {
            latest: None,
            update_available: false,
        }
    );

    // Prerelease build considers prereleases as well as stable tags.
    assert_eq!(
        evaluate_update(&v("0.1.0-rc.2"), &remote),
        UpdateEvaluation {
            latest: Some(v("0.2.0-rc.1")),
            update_available: true,
        }
    );
    assert_eq!(
        evaluate_update(&v("0.1.0-rc.2"), &[v("0.1.0-rc.1"), v("0.1.0")]),
        UpdateEvaluation {
            latest: Some(v("0.1.0")),
            update_available: true,
        }
    );

    // Local build newer than latest remote tag: no update available.
    assert_eq!(
        evaluate_update(&v("0.3.0"), &[v("0.1.0"), v("0.2.0")]),
        UpdateEvaluation {
            latest: Some(v("0.2.0")),
            update_available: false,
        }
    );
}

#[test]
fn notice_eligibility_matrix_covers_all_gates_and_24h_clock() {
    let base = NoticeInput {
        command_succeeded: true,
        human_mode: true,
        stdin_is_terminal: true,
        stderr_is_terminal: true,
        ci_set: false,
        no_update_check_env: None,
        subcommand: SubcommandKind::Other,
        last_check_unix: None,
        now_unix: 1_700_000_000,
    };
    assert!(notice_eligible(&base));

    let cases = [
        (
            "failed command",
            NoticeInput {
                command_succeeded: false,
                ..base
            },
            false,
        ),
        (
            "json mode",
            NoticeInput {
                human_mode: false,
                ..base
            },
            false,
        ),
        (
            "non-tty stdin",
            NoticeInput {
                stdin_is_terminal: false,
                ..base
            },
            false,
        ),
        (
            "non-tty stderr",
            NoticeInput {
                stderr_is_terminal: false,
                ..base
            },
            false,
        ),
        (
            "CI present",
            NoticeInput {
                ci_set: true,
                ..base
            },
            false,
        ),
        (
            "KALIBR_NO_UPDATE_CHECK=1",
            NoticeInput {
                no_update_check_env: Some("1"),
                ..base
            },
            false,
        ),
        (
            "KALIBR_NO_UPDATE_CHECK=true",
            NoticeInput {
                no_update_check_env: Some("true"),
                ..base
            },
            false,
        ),
        (
            "KALIBR_NO_UPDATE_CHECK=0 does not disable",
            NoticeInput {
                no_update_check_env: Some("0"),
                ..base
            },
            true,
        ),
        (
            "KALIBR_NO_UPDATE_CHECK=false does not disable",
            NoticeInput {
                no_update_check_env: Some("false"),
                ..base
            },
            true,
        ),
        (
            "mcp subcommand",
            NoticeInput {
                subcommand: SubcommandKind::Mcp,
                ..base
            },
            false,
        ),
        (
            "update subcommand",
            NoticeInput {
                subcommand: SubcommandKind::Update,
                ..base
            },
            false,
        ),
        (
            "checked 23h59m59s ago",
            NoticeInput {
                last_check_unix: Some(base.now_unix - (UPDATE_CHECK_INTERVAL_SECS - 1)),
                ..base
            },
            false,
        ),
        (
            "checked exactly 24h ago",
            NoticeInput {
                last_check_unix: Some(base.now_unix - UPDATE_CHECK_INTERVAL_SECS),
                ..base
            },
            true,
        ),
        (
            "clock skew (last check in future)",
            NoticeInput {
                last_check_unix: Some(base.now_unix + 60),
                ..base
            },
            false,
        ),
    ];

    for (label, input, expected) in cases {
        assert_eq!(notice_eligible(&input), expected, "case `{label}`");
    }

    assert!(is_check_due(None, 0));
    assert!(!is_check_due(
        Some(100),
        100 + UPDATE_CHECK_INTERVAL_SECS - 1
    ));
    assert!(is_check_due(Some(100), 100 + UPDATE_CHECK_INTERVAL_SECS));
}

#[test]
fn state_dir_resolution_and_timestamp_round_trip() {
    assert_eq!(
        state_dir_from_env(
            false,
            Some(OsStr::new("/xdg/cfg")),
            Some(OsStr::new("/home/u")),
            None,
        ),
        Some(PathBuf::from("/xdg/cfg/kalibr"))
    );
    assert_eq!(
        state_dir_from_env(
            false,
            Some(OsStr::new("")),
            Some(OsStr::new("/home/u")),
            None
        ),
        Some(PathBuf::from("/home/u/.config/kalibr"))
    );
    assert_eq!(state_dir_from_env(false, None, None, None), None);
    assert_eq!(
        state_dir_from_env(
            true,
            Some(OsStr::new("/xdg/cfg")),
            Some(OsStr::new("/home/u")),
            Some(OsStr::new("C:\\Users\\u\\AppData\\Roaming")),
        ),
        Some(PathBuf::from("C:\\Users\\u\\AppData\\Roaming").join("kalibr"))
    );
    assert_eq!(
        state_dir_from_env(true, None, Some(OsStr::new("C:\\Users\\u")), None),
        None
    );

    assert_eq!(
        parse_timestamp(&format_timestamp(1_765_000_000)),
        Some(1_765_000_000)
    );
    assert_eq!(parse_timestamp("not-a-number"), None);
    assert_eq!(parse_timestamp(""), None);

    let dir = LocalTempDir::new("update-state");
    let state_file = dir.path.join("nested").join("last-update-check");
    assert!(matches!(read_last_check(&state_file), Ok(None)));
    assert!(write_last_check(&state_file, 1_765_000_123).is_ok());
    assert!(matches!(
        read_last_check(&state_file),
        Ok(Some(1_765_000_123))
    ));

    // Malformed content returns Err rather than silently treating as first-run.
    assert!(fs::write(&state_file, "corrupt").is_ok());
    assert!(read_last_check(&state_file).is_err());

    #[cfg(unix)]
    {
        let victim = dir.path.join("victim.txt");
        assert!(fs::write(&victim, "keep-me").is_ok());
        let link = dir.path.join("nested").join("symlink-state");
        assert!(std::os::unix::fs::symlink(&victim, &link).is_ok());
        assert!(read_last_check(&link).is_err());
        assert!(write_last_check(&link, 1_765_000_999).is_err());
        assert_eq!(fs::read_to_string(&victim).ok().as_deref(), Some("keep-me"));
    }
}

#[test]
fn detect_install_method_distinguishes_installer_cargo_and_unknown() {
    let dir = LocalTempDir::new("install-method");
    let bin_dir = dir.path.join("cargo-home").join("bin");
    assert!(fs::create_dir_all(&bin_dir).is_ok());
    let exe_in_cargo = bin_dir.join("kalibr");
    assert!(fs::write(&exe_in_cargo, "").is_ok());

    // Without updater in CARGO_HOME/bin -> Cargo
    assert_eq!(updater_path_next_to(Some(&exe_in_cargo)), None);
    assert_eq!(
        detect_install_method(
            Some(&exe_in_cargo),
            Some(dir.path.join("cargo-home").as_os_str()),
            None,
        ),
        InstallMethod::Cargo
    );

    // Without CARGO_HOME, via HOME/.cargo/bin -> Cargo
    let home_dir = dir.path.join("home");
    let home_cargo_bin = home_dir.join(".cargo").join("bin");
    assert!(fs::create_dir_all(&home_cargo_bin).is_ok());
    let exe_in_home = home_cargo_bin.join("kalibr");
    assert!(fs::write(&exe_in_home, "").is_ok());
    assert_eq!(
        detect_install_method(Some(&exe_in_home), None, Some(home_dir.as_os_str())),
        InstallMethod::Cargo
    );

    // Symlinked updater must be treated as absent (not Installer).
    #[cfg(unix)]
    {
        let target = dir.path.join("other-updater");
        assert!(fs::write(&target, "").is_ok());
        let symlink_updater = bin_dir.join(updater_filename());
        assert!(std::os::unix::fs::symlink(&target, &symlink_updater).is_ok());
        assert_eq!(updater_path_next_to(Some(&exe_in_cargo)), None);
        assert_eq!(
            detect_install_method(
                Some(&exe_in_cargo),
                Some(dir.path.join("cargo-home").as_os_str()),
                None,
            ),
            InstallMethod::Cargo
        );
        assert!(fs::remove_file(&symlink_updater).is_ok());
    }

    // Sibling regular-file updater present -> Installer (takes precedence over CARGO_HOME/bin)
    let updater = bin_dir.join(updater_filename());
    assert!(fs::write(&updater, "").is_ok());
    assert_eq!(
        updater_path_next_to(Some(&exe_in_cargo)),
        fs::canonicalize(&updater).ok()
    );
    assert_eq!(
        detect_install_method(
            Some(&exe_in_cargo),
            Some(dir.path.join("cargo-home").as_os_str()),
            None,
        ),
        InstallMethod::Installer
    );

    // Canonicalized exe symlink finds regular updater in target directory.
    #[cfg(unix)]
    {
        let exe_link_dir = dir.path.join("usr-local-bin");
        assert!(fs::create_dir_all(&exe_link_dir).is_ok());
        let exe_link = exe_link_dir.join("kalibr");
        assert!(std::os::unix::fs::symlink(&exe_in_cargo, &exe_link).is_ok());
        assert!(updater_path_next_to(Some(&exe_link)).is_some());
    }

    // Unrelated directory -> Unknown
    let other_dir = dir.path.join("target").join("debug");
    assert!(fs::create_dir_all(&other_dir).is_ok());
    let other_exe = other_dir.join("kalibr");
    assert!(fs::write(&other_exe, "").is_ok());
    assert_eq!(
        detect_install_method(
            Some(&other_exe),
            Some(dir.path.join("cargo-home").as_os_str()),
            Some(home_dir.as_os_str()),
        ),
        InstallMethod::Unknown
    );
    assert_eq!(
        detect_install_method(None::<&Path>, None, None),
        InstallMethod::Unknown
    );
}

#[test]
fn prompt_update_consent_accepts_only_y_and_bounds_blocking_stdin() {
    assert_eq!(CONSENT_PROMPT_TIMEOUT, Duration::from_secs(30));

    let cur = v("0.1.0");
    let lat = v("0.2.0");

    for (input, expected) in [
        ("y\n", true),
        ("Y\n", true),
        (" y \r\n", true),
        ("n\n", false),
        ("\n", false),
        ("yes\n", false),
        ("", false),
    ] {
        let reader = Cursor::new(input.as_bytes().to_vec());
        let mut err = Vec::new();
        let got = prompt_update_consent_with_timeout(
            reader,
            &mut err,
            &cur,
            &lat,
            Duration::from_secs(5),
        );
        assert_eq!(got, expected, "input {input:?}");
        let printed = String::from_utf8_lossy(&err);
        assert!(printed.contains("0.2.0"), "{printed:?}");
        assert!(printed.contains("Update now? [y/N]"), "{printed:?}");
        assert!(!printed.contains('\n'), "must be one line: {printed:?}");
    }

    // Blocking reader with open write end times out cleanly at injected short duration.
    let (reader, writer) = match std::io::pipe() {
        Ok(ends) => ends,
        Err(err) => panic!("pipe failed: {err}"),
    };
    let mut err = Vec::new();
    let started = Instant::now();
    let accepted = prompt_update_consent_with_timeout(
        BufReader::new(reader),
        &mut err,
        &cur,
        &lat,
        Duration::from_millis(30),
    );
    let elapsed = started.elapsed();
    drop(writer);
    assert!(!accepted);
    assert!(
        elapsed < Duration::from_millis(500),
        "prompt timeout took too long: {elapsed:?}"
    );
}
