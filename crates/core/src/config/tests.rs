use std::io::ErrorKind;
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

/// The defaults plus the starter family table `init` writes.
fn initialized_default() -> ProjectConfig {
    let mut config = ProjectConfig::default();
    config.review.families = starter_families();
    config
}

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        loop {
            let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "kalibr-config-{label}-{}-{seq}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => panic!("cannot create {}: {err}", path.display()),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn init_and_load_round_trip() {
    let root = TempDir::new("init-load");
    let init = ProjectConfig::init_in(root.path(), false);
    assert!(init.is_ok(), "init failed: {init:?}");

    let loaded = ProjectConfig::load(root.path());
    assert_eq!(loaded.ok(), Some(initialized_default()));
}

#[test]
fn review_section_without_cross_family_defaults_to_true() {
    let raw = "[review]\nrequired_on = [\"crates/core/**\"]\n";
    let cfg: ProjectConfig = match toml::from_str(raw) {
        Ok(cfg) => cfg,
        Err(err) => panic!("expected valid config: {err}"),
    };
    assert!(cfg.review.cross_family);
    assert_eq!(cfg.review.required_on, vec!["crates/core/**".to_string()]);
}

#[test]
fn init_in_refuses_to_overwrite_existing_config_unless_forced() {
    let root = TempDir::new("init-overwrite");
    assert!(ProjectConfig::init_in(root.path(), false).is_ok());

    let config_path = root.path().join(CONFIG_FILE_NAME);
    assert!(fs::write(&config_path, "base_branch = \"develop\"\n").is_ok());

    let second = ProjectConfig::init_in(root.path(), false);
    assert!(matches!(
        second,
        Err(Error::InvalidConfig { ref path, ref message })
            if path == &config_path && message.contains("--force")
    ));
    assert_eq!(
        fs::read_to_string(&config_path).ok().as_deref(),
        Some("base_branch = \"develop\"\n")
    );

    assert!(ProjectConfig::init_in(root.path(), true).is_ok());
    assert_eq!(
        ProjectConfig::load(root.path()).ok(),
        Some(initialized_default())
    );
}

#[test]
fn default_config_template_contains_documented_keys() {
    let template = render_config_template("main", None);
    for expected in [
        "work_items_dir = \"docs/work-items\"",
        "trailer = \"Work-Item\"",
        "base_branch = \"main\"",
        "finish_mode = \"merge\"",
        "# [gate]",
        "[review]",
        "cross_family = true",
        "required_on = []",
        "[review.families]",
        "The gate is the command that must pass",
        "e.g. [\"crates/*/src/**\"",
    ] {
        assert!(
            template.contains(expected),
            "render_config_template missing {expected:?}"
        );
    }
    assert!(
        !template.contains("metrics_file"),
        "generated template omits unused metrics_file"
    );
    // Also verify `init_in` actually writes the template, not an empty file.
    let root = TempDir::new("init-template");
    assert!(ProjectConfig::init_in(root.path(), false).is_ok());
    let written = fs::read_to_string(root.path().join(CONFIG_FILE_NAME)).unwrap_or_default();
    assert_eq!(written, template);
}

#[test]
fn detect_base_branch_matrix() {
    let cases = [
        (
            "origin/HEAD wins over local main/master/current",
            BaseBranchFacts {
                origin_head_ref: Some("refs/remotes/origin/develop".to_string()),
                local_branches: vec!["main".into(), "master".into(), "feat".into()],
                current_branch: Some("feat".to_string()),
            },
            "develop",
        ),
        (
            "origin/HEAD supports slash branch names",
            BaseBranchFacts {
                origin_head_ref: Some("refs/remotes/origin/release/v1".to_string()),
                local_branches: vec!["main".into()],
                current_branch: Some("main".to_string()),
            },
            "release/v1",
        ),
        (
            "malformed or HEAD origin_head_ref falls through to local main",
            BaseBranchFacts {
                origin_head_ref: Some("refs/remotes/origin/HEAD".to_string()),
                local_branches: vec!["master".into(), "main".into()],
                current_branch: Some("feat".to_string()),
            },
            "main",
        ),
        (
            "non-origin origin_head_ref falls through to local master",
            BaseBranchFacts {
                origin_head_ref: Some("refs/heads/other".to_string()),
                local_branches: vec!["master".into(), "feat".into()],
                current_branch: Some("feat".to_string()),
            },
            "master",
        ),
        (
            "local main beats local master and current branch",
            BaseBranchFacts {
                origin_head_ref: None,
                local_branches: vec!["master".into(), "main".into()],
                current_branch: Some("master".to_string()),
            },
            "main",
        ),
        (
            "local master beats current feature branch",
            BaseBranchFacts {
                origin_head_ref: None,
                local_branches: vec!["master".into(), "feat".into()],
                current_branch: Some("feat".to_string()),
            },
            "master",
        ),
        (
            "current branch used when no origin/HEAD, main, or master",
            BaseBranchFacts {
                origin_head_ref: None,
                local_branches: vec!["trunk".into(), "feat".into()],
                current_branch: Some("trunk".to_string()),
            },
            "trunk",
        ),
        (
            "unborn current branch used when local_branches is empty",
            BaseBranchFacts {
                origin_head_ref: None,
                local_branches: Vec::new(),
                current_branch: Some("trunk".to_string()),
            },
            "trunk",
        ),
        (
            "detached HEAD without main/master falls back to main",
            BaseBranchFacts {
                origin_head_ref: None,
                local_branches: vec!["develop".into()],
                current_branch: None,
            },
            "main",
        ),
        (
            "empty facts fall back to main",
            BaseBranchFacts::default(),
            "main",
        ),
    ];

    for (label, facts, expected) in cases {
        assert_eq!(detect_base_branch(&facts), expected, "{label}");
    }
}

#[test]
fn detect_gate_command_matrix() {
    let pkg_with_test = Some(r#"{"name":"app","scripts":{"test":"vitest run"}}"#.to_string());
    let cases = [
        ("empty probe", GateProbe::default(), None),
        (
            "cargo alone",
            GateProbe {
                has_cargo_toml: true,
                ..GateProbe::default()
            },
            Some("cargo test"),
        ),
        (
            "cargo takes priority over node/go/python",
            GateProbe {
                has_cargo_toml: true,
                package_json: pkg_with_test.clone(),
                has_go_mod: true,
                pyproject_toml: Some("[tool.pytest.ini_options]\n".to_string()),
                ..GateProbe::default()
            },
            Some("cargo test"),
        ),
        (
            "package.json with test script and no lockfile -> npm test",
            GateProbe {
                package_json: pkg_with_test.clone(),
                ..GateProbe::default()
            },
            Some("npm test"),
        ),
        (
            "package.json with pnpm-lock.yaml -> pnpm test",
            GateProbe {
                package_json: pkg_with_test.clone(),
                has_pnpm_lock: true,
                ..GateProbe::default()
            },
            Some("pnpm test"),
        ),
        (
            "package.json with yarn.lock -> yarn test",
            GateProbe {
                package_json: pkg_with_test.clone(),
                has_yarn_lock: true,
                ..GateProbe::default()
            },
            Some("yarn test"),
        ),
        (
            "package.json with bun lock -> bun test",
            GateProbe {
                package_json: pkg_with_test.clone(),
                has_bun_lock: true,
                ..GateProbe::default()
            },
            Some("bun test"),
        ),
        (
            "package.json without scripts ignored",
            GateProbe {
                package_json: Some(r#"{"name":"app"}"#.to_string()),
                ..GateProbe::default()
            },
            None,
        ),
        (
            "package.json without test script ignored",
            GateProbe {
                package_json: Some(r#"{"scripts":{"build":"tsc"}}"#.to_string()),
                ..GateProbe::default()
            },
            None,
        ),
        (
            "package.json with blank test script ignored",
            GateProbe {
                package_json: Some(r#"{"scripts":{"test":"   "}}"#.to_string()),
                ..GateProbe::default()
            },
            None,
        ),
        (
            "package.json with non-string test script ignored",
            GateProbe {
                package_json: Some(r#"{"scripts":{"test":123}}"#.to_string()),
                ..GateProbe::default()
            },
            None,
        ),
        (
            "package.json with npm init default stub ignored",
            GateProbe {
                package_json: Some(
                    r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#
                        .to_string(),
                ),
                ..GateProbe::default()
            },
            None,
        ),
        (
            "package.json with npm init default stub falls through to go.mod",
            GateProbe {
                package_json: Some(
                    r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#
                        .to_string(),
                ),
                has_go_mod: true,
                ..GateProbe::default()
            },
            Some("go test ./..."),
        ),
        (
            "invalid package.json falls through to go.mod",
            GateProbe {
                package_json: Some("{invalid json".to_string()),
                has_go_mod: true,
                ..GateProbe::default()
            },
            Some("go test ./..."),
        ),
        (
            "package.json without test script falls through to go.mod",
            GateProbe {
                package_json: Some(r#"{"scripts":{"lint":"eslint"}}"#.to_string()),
                has_go_mod: true,
                ..GateProbe::default()
            },
            Some("go test ./..."),
        ),
        (
            "go.mod alone",
            GateProbe {
                has_go_mod: true,
                ..GateProbe::default()
            },
            Some("go test ./..."),
        ),
        (
            "go.mod beats pyproject.toml",
            GateProbe {
                has_go_mod: true,
                pyproject_toml: Some("[tool.pytest.ini_options]\n".to_string()),
                ..GateProbe::default()
            },
            Some("go test ./..."),
        ),
        (
            "pyproject.toml with [tool.pytest.ini_options]",
            GateProbe {
                pyproject_toml: Some("[tool.pytest.ini_options]\naddopts = \"-q\"\n".to_string()),
                ..GateProbe::default()
            },
            Some("pytest"),
        ),
        (
            "pyproject.toml with [tool.pytest]",
            GateProbe {
                pyproject_toml: Some("[tool.pytest]\nminversion = \"7.0\"\n".to_string()),
                ..GateProbe::default()
            },
            Some("pytest"),
        ),
        (
            "pyproject.toml with commented [tool.pytest] ignored",
            GateProbe {
                pyproject_toml: Some(
                    "# [tool.pytest.ini_options]\n[project]\nname = \"x\"\n".to_string(),
                ),
                ..GateProbe::default()
            },
            None,
        ),
        (
            "pyproject.toml with string containing [tool.pytest] ignored",
            GateProbe {
                pyproject_toml: Some("[project]\ndescription = \"[tool.pytest]\"\n".to_string()),
                ..GateProbe::default()
            },
            None,
        ),
        (
            "pyproject.toml without pytest table ignored",
            GateProbe {
                pyproject_toml: Some("[tool.ruff]\nline-length = 100\n".to_string()),
                ..GateProbe::default()
            },
            None,
        ),
        (
            "invalid pyproject.toml ignored",
            GateProbe {
                pyproject_toml: Some("[tool.pytest\n".to_string()),
                ..GateProbe::default()
            },
            None,
        ),
    ];

    for (label, probe, expected) in cases {
        assert_eq!(detect_gate_command(&probe), expected, "{label}");
    }
}

#[test]
fn render_config_template_writes_active_gate_and_escapes_toml_strings() {
    let rendered = render_config_template("trunk\"quote", Some("cargo test"));
    assert!(!rendered.contains("metrics_file"), "{rendered}");
    assert!(
        rendered.contains("[gate]\ncommand = \"cargo test\""),
        "{rendered}"
    );
    let parsed: ProjectConfig = match toml::from_str(&rendered) {
        Ok(cfg) => cfg,
        Err(err) => panic!("expected rendered config to parse: {err}\n{rendered}"),
    };
    assert_eq!(parsed.base_branch, "trunk\"quote");
    assert_eq!(
        parsed.gate,
        Some(GateConfig {
            command: "cargo test".to_string(),
            run_by: GateRunBy::Agent,
        })
    );
    assert_eq!(parsed.metrics_file, ".kalibr/deliveries.jsonl");
}

#[test]
fn agents_section_is_at_most_ten_lines_and_upsert_is_idempotent() {
    let section = kalibr_agents_section(GateRunBy::Agent);
    assert!(
        section.lines().count() <= 10,
        "AGENTS section must be <= 10 lines, got {}",
        section.lines().count()
    );

    let root = TempDir::new("agents-upsert");
    let agents_path = root.path().join(AGENTS_FILE_NAME);

    // Missing file -> creates AGENTS.md; rerun is byte-identical.
    assert!(upsert_agents_md(root.path()).is_ok());
    let first = fs::read(&agents_path).unwrap_or_default();
    assert!(upsert_agents_md(root.path()).is_ok());
    let second = fs::read(&agents_path).unwrap_or_default();
    assert_eq!(first, second);

    // Existing content outside markers is preserved verbatim and CRLF style is preserved everywhere.
    let seeded = "# Project Rules\r\nKeep things simple.\r\n\r\n<!-- kalibr:start -->\r\nold content\r\n<!-- kalibr:end -->\r\n# Footer\r\n";
    assert!(fs::write(&agents_path, seeded).is_ok());
    assert!(upsert_agents_md(root.path()).is_ok());
    let updated = fs::read_to_string(&agents_path).unwrap_or_default();
    assert!(
        updated
            .starts_with("# Project Rules\r\nKeep things simple.\r\n\r\n<!-- kalibr:start -->\r\n")
    );
    assert!(updated.ends_with("<!-- kalibr:end -->\r\n# Footer\r\n"));
    assert!(!updated.contains("old content"));
    assert!(
        !updated.replace("\r\n", "").contains('\n'),
        "CRLF file must not gain bare LF line endings: {updated:?}"
    );
    assert!(upsert_agents_md(root.path()).is_ok());
    assert_eq!(
        fs::read_to_string(&agents_path).unwrap_or_default(),
        updated
    );

    // CRLF file without markers preserves CRLF including in appended section.
    let crlf_plain = "# Notes\r\nBody\r\n";
    assert!(fs::write(&agents_path, crlf_plain).is_ok());
    assert!(upsert_agents_md(root.path()).is_ok());
    let crlf_appended = fs::read_to_string(&agents_path).unwrap_or_default();
    assert!(
        !crlf_appended.replace("\r\n", "").contains('\n'),
        "CRLF file must stay CRLF: {crlf_appended:?}"
    );
    assert!(upsert_agents_md(root.path()).is_ok());
    assert_eq!(
        fs::read_to_string(&agents_path).unwrap_or_default(),
        crlf_appended
    );

    // A repository whose `.delivery.toml` says `run_by = "host"` gets the host text: an existing
    // agent section is replaced, and an invalid config is an error that leaves the file alone.
    let host_root = TempDir::new("agents-upsert-host");
    let host_agents = host_root.path().join(AGENTS_FILE_NAME);
    let host_config = host_root.path().join(CONFIG_FILE_NAME);
    let agent_section = kalibr_agents_section(GateRunBy::Agent);
    let seeded = format!("# Rules\n\n{agent_section}\n# Footer\n");
    assert!(fs::write(&host_agents, &seeded).is_ok());
    assert!(
        fs::write(
            &host_config,
            "[gate]\ncommand = \"true\"\nrun_by = \"host\"\n[review]\ncross_family = false\n"
        )
        .is_ok()
    );
    assert!(upsert_agents_md(host_root.path()).is_ok());
    assert_eq!(
        fs::read_to_string(&host_agents).unwrap_or_default(),
        format!(
            "# Rules\n\n{}\n# Footer\n",
            kalibr_agents_section(GateRunBy::Host)
        )
    );
    assert!(fs::write(&host_config, "[gate]\nrun_by = \"both\"\n").is_ok());
    let before = fs::read(&host_agents).unwrap_or_default();
    assert!(matches!(
        upsert_agents_md(host_root.path()),
        Err(Error::InvalidToml { .. })
    ));
    assert_eq!(fs::read(&host_agents).unwrap_or_default(), before);

    // Markers inside fenced code blocks (``` or ~~~) or inline text are ignored.
    let fenced = concat!(
        "# Docs\n\n",
        "```markdown\n",
        "<!-- kalibr:start -->\n",
        "```\n\n",
        "KEEP THIS PARAGRAPH.\n\n",
        "~~~\n",
        "<!-- kalibr:end -->\n",
        "~~~\n",
    );
    assert!(fs::write(&agents_path, fenced).is_ok());
    assert!(upsert_agents_md(root.path()).is_ok());
    let after_fenced = fs::read_to_string(&agents_path).unwrap_or_default();
    assert!(after_fenced.starts_with(fenced), "{after_fenced}");
    assert!(
        after_fenced.contains("KEEP THIS PARAGRAPH."),
        "{after_fenced}"
    );
    assert!(upsert_agents_md(root.path()).is_ok());
    assert_eq!(
        fs::read_to_string(&agents_path).unwrap_or_default(),
        after_fenced
    );

    // Inline marker text is not treated as a standalone marker line.
    let inline_bad = "inline <!-- kalibr:start -->\n<!-- kalibr:end -->\n";
    assert!(matches!(
        render_agents_md(&agents_path, Some(inline_bad), GateRunBy::Agent),
        Err(Error::InvalidConfig { .. })
    ));

    // Indented 4-space code block markers are ignored; content between them stays untouched.
    let indented = concat!(
        "    <!-- kalibr:start -->\n\n",
        "Paragraph to keep untouched.\n\n",
        "    <!-- kalibr:end -->\n",
    );
    assert!(fs::write(&agents_path, indented).is_ok());
    assert!(upsert_agents_md(root.path()).is_ok());
    let after_indented = fs::read_to_string(&agents_path).unwrap_or_default();
    assert!(after_indented.starts_with(indented), "{after_indented}");
    assert!(
        after_indented.contains("Paragraph to keep untouched."),
        "{after_indented}"
    );
    assert!(
        after_indented.contains(AGENTS_START_MARKER),
        "{after_indented}"
    );
    assert!(upsert_agents_md(root.path()).is_ok());
    assert_eq!(
        fs::read_to_string(&agents_path).unwrap_or_default(),
        after_indented
    );

    // Unclosed fenced code block is rejected with InvalidConfig instead of appending.
    let unclosed_fence = "# Docs\n```markdown\n<!-- kalibr:start -->\n";
    assert!(matches!(
        render_agents_md(&agents_path, Some(unclosed_fence), GateRunBy::Agent),
        Err(Error::InvalidConfig { .. })
    ));

    // Existing file without markers appends cleanly and stays byte-identical on rerun.
    for initial in ["", "# Notes", "# Notes\n", "# Notes\n\n"] {
        assert!(fs::write(&agents_path, initial).is_ok());
        assert!(upsert_agents_md(root.path()).is_ok());
        let once = fs::read_to_string(&agents_path).unwrap_or_default();
        assert!(once.starts_with(initial), "{initial:?} -> {once:?}");
        assert!(once.contains(AGENTS_START_MARKER));
        assert!(upsert_agents_md(root.path()).is_ok());
        assert_eq!(fs::read_to_string(&agents_path).unwrap_or_default(), once);
    }

    // Malformed markers fail with InvalidConfig.
    for bad in [
        "<!-- kalibr:start -->\nunclosed",
        "orphan\n<!-- kalibr:end -->",
        "<!-- kalibr:end -->\n<!-- kalibr:start -->",
        "<!-- kalibr:start -->\n<!-- kalibr:start -->\n<!-- kalibr:end -->",
    ] {
        let res = render_agents_md(&agents_path, Some(bad), GateRunBy::Agent);
        assert!(
            matches!(res, Err(Error::InvalidConfig { .. })),
            "expected error for {bad:?}, got {res:?}"
        );
    }
}

#[test]
fn config_validation_rejects_bad_trailers_and_work_items_dirs() {
    let root = TempDir::new("validation");
    let path = root.path().join(CONFIG_FILE_NAME);
    for (key, value) in [
        ("trailer", "Work-Item)%nGHOST%n"),
        ("trailer", "-lead"),
        ("trailer", "snake_case"),
        ("trailer", "has space"),
        ("trailer", ""),
        ("work_items_dir", "../shared"),
        ("work_items_dir", "/abs/items"),
        ("work_items_dir", "docs/../../x"),
        ("work_items_dir", "."),
        ("work_items_dir", "./docs"),
        ("work_items_dir", ""),
    ] {
        // `cross_family = false` keeps the missing family table out of the verdict: only the
        // key under test can make this config invalid.
        let toml = format!("{key} = \"{value}\"\n[review]\ncross_family = false\n");
        assert!(fs::write(&path, toml).is_ok());
        match ProjectConfig::load(root.path()) {
            Err(Error::InvalidConfig { message, .. }) => {
                assert!(message.contains(key), "{key}={value:?}: {message}");
            }
            other => panic!("{key}={value:?} must be rejected, got {other:?}"),
        }
    }
    let ok_toml = "trailer = \"Closes-Item2\"\nwork_items_dir = \"backlog/items\"\n[review]\ncross_family = false\n";
    assert!(fs::write(&path, ok_toml).is_ok());
    assert!(ProjectConfig::load(root.path()).is_ok());
}

#[test]
fn parses_gate_and_pr_mode() {
    let root = TempDir::new("pr-mode");
    let path = root.path().join(CONFIG_FILE_NAME);
    let content = r#"
work_items_dir = "work-items"
finish_mode = "pr"

[gate]
command = "cargo test --workspace"

[review]
cross_family = true
required_on = ["crates/core/**"]

[review.families]
acme = ["acme"]
"#;
    assert!(fs::write(&path, content).is_ok());

    let config = ProjectConfig::load(root.path());
    assert!(config.is_ok(), "load failed: {config:?}");
    if let Ok(cfg) = config {
        assert_eq!(cfg.work_items_dir, "work-items");
        assert_eq!(cfg.finish_mode, FinishMode::Pr);
        assert_eq!(
            cfg.gate,
            Some(GateConfig {
                command: "cargo test --workspace".to_string(),
                run_by: GateRunBy::Agent,
            })
        );
        assert_eq!(cfg.review.required_on, vec!["crates/core/**".to_string()]);
    }
}

fn load_toml(label: &str, toml: &str) -> Result<ProjectConfig> {
    let root = TempDir::new(label);
    assert!(fs::write(root.path().join(CONFIG_FILE_NAME), toml).is_ok());
    ProjectConfig::load(root.path())
}

/// The `message_check` of a loaded config, `None` when the table or the key is absent.
fn message_check_of(toml: &str) -> Option<String> {
    match load_toml(
        "commit-valid",
        &format!("{toml}\n[review]\ncross_family = false\n"),
    ) {
        Ok(config) => config.commit.message_check,
        Err(err) => panic!("{toml:?}: {err}"),
    }
}

#[test]
fn finish_behind_base_defaults_to_refuse_and_only_knows_its_two_values() {
    let behind = |toml: &str| {
        let toml = format!("[review]\ncross_family = false\n{toml}");
        load_toml("behind-base", &toml).map(|c| c.finish.behind_base)
    };
    assert!(matches!(behind(""), Ok(BehindBase::Refuse)));
    assert!(matches!(behind("[finish]\n"), Ok(BehindBase::Refuse)));
    assert!(matches!(
        behind("[finish]\nbehind_base = \"refuse\"\n"),
        Ok(BehindBase::Refuse)
    ));
    assert!(matches!(
        behind("[finish]\nbehind_base = \"catch_up\"\n"),
        Ok(BehindBase::CatchUp)
    ));
    // An unknown strategy or key makes the file invalid: it never silently means `refuse`.
    for bad in [
        "[finish]\nbehind_base = \"rebase\"\n",
        "[finish]\nbehind_base = true\n",
        "[finish]\nbehindbase = \"catch_up\"\n",
    ] {
        let result = behind(bad);
        assert!(
            matches!(&result, Err(Error::InvalidToml { .. })),
            "{bad:?} -> {result:?}"
        );
    }
}

#[test]
fn commit_message_check_is_optional_and_parsed() {
    assert_eq!(message_check_of("base_branch = \"main\"\n"), None);
    assert_eq!(message_check_of("[commit]\n"), None);
    assert_eq!(
        message_check_of("[commit]\nmessage_check = \"npx commitlint\"\n"),
        Some("npx commitlint".to_string())
    );
}

/// A typo is a parse error naming the key; a blank command is a validation error.
#[test]
fn commit_table_rejects_unknown_keys() {
    let res = load_toml("commit-unknown", "[commit]\nmessage_chek = \"x\"\n");
    let text = res
        .as_ref()
        .err()
        .map(ToString::to_string)
        .unwrap_or_default();
    assert!(
        matches!(res, Err(Error::InvalidToml { .. })) && text.contains("message_chek"),
        "{text}"
    );
}

#[test]
fn commit_message_check_must_not_be_blank() {
    for blank in ["", "  \\t"] {
        let toml = format!("[commit]\nmessage_check = \"{blank}\"\n");
        let res = load_toml("commit-blank", &toml);
        let text = res
            .as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or_default();
        assert!(
            matches!(res, Err(Error::InvalidConfig { .. }))
                && text.contains("commit.message_check"),
            "{blank:?}: {text}"
        );
    }
}

#[cfg(unix)]
#[test]
fn init_and_upsert_agents_refuse_symlinks() {
    use std::os::unix::fs::symlink;

    let outside = TempDir::new("symlink-outside");
    let outside_cfg = outside.path().join("outside-cfg.toml");
    let outside_agents = outside.path().join("outside-agents.md");
    assert!(fs::write(&outside_cfg, "original = true\n").is_ok());
    assert!(fs::write(&outside_agents, "original agents\n").is_ok());

    // Symlinked .delivery.toml (both forced and dangling) is refused.
    let root_cfg = TempDir::new("symlink-cfg");
    let cfg_link = root_cfg.path().join(CONFIG_FILE_NAME);
    assert!(symlink(&outside_cfg, &cfg_link).is_ok());
    let res = ProjectConfig::init_in(root_cfg.path(), true);
    assert!(
        matches!(res, Err(Error::InvalidConfig { ref path, .. }) if path == &cfg_link),
        "expected InvalidConfig for symlinked .delivery.toml, got {res:?}"
    );
    assert_eq!(
        fs::read_to_string(&outside_cfg).ok().as_deref(),
        Some("original = true\n")
    );

    let root_dangling = TempDir::new("symlink-dangling");
    let dangling_target = outside.path().join("never-created.toml");
    let dangling_link = root_dangling.path().join(CONFIG_FILE_NAME);
    assert!(symlink(&dangling_target, &dangling_link).is_ok());
    let res = ProjectConfig::init_in(root_dangling.path(), false);
    assert!(
        matches!(res, Err(Error::InvalidConfig { ref path, .. }) if path == &dangling_link),
        "expected InvalidConfig for dangling .delivery.toml symlink, got {res:?}"
    );
    assert!(!dangling_target.exists());

    // Symlinked AGENTS.md is refused.
    let root_agents = TempDir::new("symlink-agents");
    let agents_link = root_agents.path().join(AGENTS_FILE_NAME);
    assert!(symlink(&outside_agents, &agents_link).is_ok());
    let res = upsert_agents_md(root_agents.path());
    assert!(
        matches!(res, Err(Error::InvalidConfig { ref path, .. }) if path == &agents_link),
        "expected InvalidConfig for symlinked AGENTS.md, got {res:?}"
    );
    assert_eq!(
        fs::read_to_string(&outside_agents).ok().as_deref(),
        Some("original agents\n")
    );

    // Escaping ancestor `docs` symlink is refused before creating `.delivery.toml` or `work-items`.
    let outside_docs = outside.path().join("outside-docs");
    assert!(fs::create_dir_all(&outside_docs).is_ok());
    let root_ancestor = TempDir::new("symlink-ancestor");
    assert!(symlink(&outside_docs, root_ancestor.path().join("docs")).is_ok());
    let res = ProjectConfig::init_in(root_ancestor.path(), false);
    assert!(
        matches!(res, Err(Error::InvalidConfig { .. })),
        "expected InvalidConfig for escaping docs ancestor, got {res:?}"
    );
    assert!(!root_ancestor.path().join(CONFIG_FILE_NAME).exists());
    assert!(!outside_docs.join("work-items").exists());
}

#[test]
fn glob_single_star_stays_inside_a_segment() {
    assert!(glob_matches("*.rs", "main.rs"));
    assert!(!glob_matches("*.rs", "src/main.rs"));
    assert!(glob_matches("src/*.rs", "src/main.rs"));
    assert!(!glob_matches("src/*.rs", "src/a/main.rs"));
    assert!(glob_matches("a*b*c", "aXXbYYc"));
    assert!(glob_matches("a*b*c", "abc"));
    assert!(!glob_matches("a*b*c", "aXXbYY"));
    assert!(glob_matches("*", "anything"));
    assert!(!glob_matches("*", "a/b"));
    assert!(glob_matches("a*", "a"));
}

#[test]
fn glob_question_mark_is_one_char() {
    assert!(glob_matches("a?c", "abc"));
    assert!(!glob_matches("a?c", "ac"));
    assert!(!glob_matches("a?c", "abbc"));
    assert!(!glob_matches("a?c", "a/c"));
    assert!(glob_matches("?", "é"));
}

#[test]
fn glob_double_star_at_end() {
    assert!(glob_matches("crates/core/**", "crates/core/src/lib.rs"));
    assert!(glob_matches("crates/core/**", "crates/core/Cargo.toml"));
    assert!(!glob_matches("crates/core/**", "crates/cli/src/main.rs"));
    assert!(!glob_matches("crates/core/**", "crates/corex/a"));
}

#[test]
fn glob_double_star_at_start_and_middle() {
    assert!(glob_matches("**/*.rs", "main.rs"));
    assert!(glob_matches("**/*.rs", "a/b/c.rs"));
    assert!(!glob_matches("**/*.rs", "a/b/c.toml"));
    assert!(glob_matches("a/**/z", "a/z"));
    assert!(glob_matches("a/**/z", "a/b/c/z"));
    assert!(!glob_matches("a/**/z", "a/b/c/y"));
    assert!(glob_matches("**/tests/**", "crates/core/tests/x.rs"));
    assert!(glob_matches("**", "any/path/at/all"));
}

#[test]
fn glob_double_star_inside_a_segment_acts_like_a_single_star() {
    assert!(glob_matches("a**b", "aXb"));
    assert!(!glob_matches("a**b", "a/b"));
}

#[test]
fn glob_literal_paths_match_exactly() {
    assert!(glob_matches("Cargo.toml", "Cargo.toml"));
    assert!(!glob_matches("Cargo.toml", "crates/Cargo.toml"));
    assert!(!glob_matches("docs", "docs/a.md"));
}

#[test]
fn glob_backtracking_and_trailing_stars_stay_exact_and_linear() {
    assert!(glob_matches("a*ab", "aaaab"));
    assert!(glob_matches("a*ab", "aab"));
    assert!(!glob_matches("a*ab", "aaac"));
    assert!(glob_matches("*ab", "abab"));
    assert!(glob_matches("a**", "a"));
    assert!(!glob_matches(
        "a*a*a*a*a*b",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    ));
    assert!(!glob_matches("**/**/**/**/**/z", "a/b/c/d/e/f/g/y"));
}

#[test]
fn glob_matches_recursive_reference_oracle_across_segment_grid() {
    fn ref_seg(p: &[char], s: &[char]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some('*'), _) => ref_seg(&p[1..], s) || (!s.is_empty() && ref_seg(p, &s[1..])),
            (Some('?'), Some(_)) => ref_seg(&p[1..], &s[1..]),
            (Some(&pc), Some(&sc)) if pc == sc => ref_seg(&p[1..], &s[1..]),
            _ => false,
        }
    }

    fn ref_match_segs(pat: &[&str], segs: &[&str]) -> bool {
        match (pat.first(), segs.first()) {
            (None, None) => true,
            (Some(&"**"), _) => {
                ref_match_segs(&pat[1..], segs)
                    || (!segs.is_empty() && ref_match_segs(pat, &segs[1..]))
            }
            (Some(&p), Some(&s)) => {
                let pc: Vec<char> = p.chars().collect();
                let sc: Vec<char> = s.chars().collect();
                ref_seg(&pc, &sc) && ref_match_segs(&pat[1..], &segs[1..])
            }
            _ => false,
        }
    }

    let pat_tokens = [
        "", "a", "b", "*", "?", "**", "a*", "*a", "a?b", "a*b", "a**", "*?a", "é",
    ];
    let mut patterns: Vec<String> = pat_tokens.iter().map(|s| (*s).to_string()).collect();
    for a in pat_tokens {
        for b in pat_tokens {
            patterns.push(format!("{a}/{b}"));
        }
    }
    patterns.extend([
        "a/**/b".to_string(),
        "**/a/**".to_string(),
        "**/**/**".to_string(),
        "a/*/b".to_string(),
        "*/**/é".to_string(),
        "a/**/b/c".to_string(),
    ]);

    let path_tokens = ["", "a", "b", "ab", "é"];
    let mut paths: Vec<String> = path_tokens.iter().map(|s| (*s).to_string()).collect();
    for a in path_tokens {
        for b in path_tokens {
            paths.push(format!("{a}/{b}"));
            for c in ["a", "b", "é"] {
                paths.push(format!("{a}/{b}/{c}"));
            }
        }
    }

    for pattern in &patterns {
        let pat_segs: Vec<&str> = pattern.split('/').collect();
        for path in &paths {
            let path_segs: Vec<&str> = path.split('/').collect();
            assert_eq!(
                glob_matches(pattern, path),
                ref_match_segs(&pat_segs, &path_segs),
                "pattern={pattern:?} path={path:?}"
            );
        }
    }

    let start = std::time::Instant::now();
    assert!(!glob_matches(
        "a*a*a*a*a*a*a*a*a*a*a*a*b",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    ));
    assert!(!glob_matches(
        "**/**/**/**/**/**/**/**/**/**/**/z",
        "a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/y"
    ));
    // Generous 1 s bound avoids CI/Windows/mutants timing flakes while still catching catastrophic backtracking.
    assert!(start.elapsed() < std::time::Duration::from_secs(1));

    let review_cfg = ReviewConfig {
        cross_family: true,
        required_on: vec!["crates/core/**".to_string(), "Cargo.toml".to_string()],
        families: FamilyTable::new(),
    };
    assert!(review_cfg.matches_path("crates/core/src/lib.rs"));
    assert!(review_cfg.matches_path("Cargo.toml"));
    assert!(!review_cfg.matches_path("crates/cli/src/main.rs"));
}

/// `init --agents` on a repository initialised before 0.3.0 replaces the old marked section with
/// the current text and leaves every byte around it alone; a CRLF file gets the CRLF-normalised
/// text.
#[test]
fn render_agents_md_replaces_the_pre_0_3_0_section_and_keeps_the_surroundings() {
    const OLD_SECTION: &str = concat!(
        "<!-- kalibr:start -->\n",
        "## Delivery workflow (kalibr)\n",
        "\n",
        "- Pick work with `kalibr ready` and read its spec with `kalibr show <ID>`.\n",
        "- Implement on a branch and do NOT commit.\n",
        "- Run `kalibr gate` until it passes.\n",
        "- Get a review from another model family and record it with `kalibr review record`.\n",
        "- Delivery is done by the host with `kalibr finish <ID> -m \"<conventional commit>\"` (one commit; never commit or merge by hand).\n",
        "<!-- kalibr:end -->",
    );
    let path = Path::new("AGENTS.md");
    let current = kalibr_agents_section(GateRunBy::Agent);
    for eol in ["\n", "\r\n"] {
        let wrap = |section: &str| {
            format!("# Rules{eol}Keep it small.{eol}{eol}{section}{eol}# Footer{eol}")
                .replace("\r\n", "\n")
                .replace('\n', eol)
        };
        let existing = wrap(OLD_SECTION);
        let rendered =
            render_agents_md(path, Some(&existing), GateRunBy::Agent).unwrap_or_default();
        assert_eq!(rendered, wrap(&current), "eol {eol:?}");
        assert!(!rendered.contains("Get a review from another model family"));
    }
}

/// The `[gate] run_by` of a loaded config.
fn run_by_of(toml: &str) -> GateRunBy {
    match load_toml(
        "gate-run-by",
        &format!("{toml}\n[review]\ncross_family = false\n"),
    ) {
        Ok(config) => config.gate_run_by(),
        Err(err) => panic!("{toml:?}: {err}"),
    }
}

#[test]
fn gate_run_by_defaults_to_agent_and_parses_both_values() {
    assert_eq!(run_by_of("base_branch = \"main\"\n"), GateRunBy::Agent);
    assert_eq!(run_by_of("[gate]\ncommand = \"true\"\n"), GateRunBy::Agent);
    assert_eq!(
        run_by_of("[gate]\ncommand = \"true\"\nrun_by = \"agent\"\n"),
        GateRunBy::Agent
    );
    assert_eq!(
        run_by_of("[gate]\ncommand = \"true\"\nrun_by = \"host\"\n"),
        GateRunBy::Host
    );
}

#[test]
fn an_unknown_gate_run_by_is_refused_with_the_key_named() {
    for value in ["both", "Host", ""] {
        let toml = format!("[gate]\ncommand = \"true\"\nrun_by = \"{value}\"\n");
        let res = load_toml("gate-run-by-bad", &toml);
        let text = res
            .as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or_default();
        assert!(
            matches!(res, Err(Error::InvalidToml { .. })) && text.contains("run_by"),
            "{value:?}: {text}"
        );
    }
}

/// Only the gate rule depends on `run_by`; each text carries exactly its own line.
#[test]
fn workflow_text_swaps_only_the_gate_line() {
    const AGENT_LINE: &str = "- Run `kalibr gate` until it passes.\n";
    const HOST_LINE: &str = "- Do NOT run `kalibr gate`: the host runs the gate once, in `kalibr finish`. Run only the checks your repository's instructions name for your change.\n";
    let agent = workflow_text(GateRunBy::Agent);
    let host = workflow_text(GateRunBy::Host);
    assert!(
        agent.contains(AGENT_LINE) && !agent.contains(HOST_LINE),
        "{agent}"
    );
    assert!(
        host.contains(HOST_LINE) && !host.contains(AGENT_LINE),
        "{host}"
    );
    assert_ne!(agent, host);
    assert_eq!(agent.replace(AGENT_LINE, HOST_LINE), host);
    assert!(!host.contains("until it passes"), "{host}");
}
