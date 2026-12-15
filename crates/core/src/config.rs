use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::git::{
    BaseBranchFacts, check_existing_ancestors, query_base_branch_facts, refuse_symlink_file,
};

pub const CONFIG_FILE_NAME: &str = ".delivery.toml";
pub const AGENTS_FILE_NAME: &str = "AGENTS.md";
pub const AGENTS_START_MARKER: &str = "<!-- kalibr:start -->";
pub const AGENTS_END_MARKER: &str = "<!-- kalibr:end -->";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FinishMode {
    /// Solo / direct integration workflow: rebase -> gate -> commit/merge on base_branch.
    Merge,
    /// Team workflow: rebase -> gate -> commit with trailer -> push branch / open PR.
    Pr,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateConfig {
    /// Shell command executed from repo root. Supports `{{base}}` placeholder.
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewConfig {
    /// Encourage or require a reviewer from a different model family than the implementer.
    #[serde(default = "default_true")]
    pub cross_family: bool,
    /// Repo-relative globs for shared contracts where cross-family review is required.
    #[serde(default)]
    pub required_on: Vec<String>,
}

impl ReviewConfig {
    /// `true` iff `path` (repo-relative, `/`-separated) matches any glob in `required_on`.
    pub fn matches_path(&self, path: &str) -> bool {
        self.required_on
            .iter()
            .any(|pattern| glob_matches(pattern, path))
    }
}

/// Pure glob matcher for `required_on` patterns over `/`-separated repo-relative paths.
///
/// - `*` matches any run of characters except `/`
/// - `?` matches exactly one character except `/`
/// - a path segment that is exactly `**` matches zero or more whole segments
pub(crate) fn glob_matches(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let segs: Vec<&str> = path.split('/').collect();
    let (p, s) = (pat.len(), segs.len());
    // table[i][j]: pat[i..] matches segs[j..]
    let mut table = vec![vec![false; s + 1]; p + 1];
    table[p][s] = true;
    for i in (0..p).rev() {
        for j in (0..=s).rev() {
            table[i][j] = if pat[i] == "**" {
                table[i + 1][j] || (j < s && table[i][j + 1])
            } else {
                j < s && glob_segment_match(pat[i], segs[j]) && table[i + 1][j + 1]
            };
        }
    }
    table[0][0]
}

fn glob_segment_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(&c) if c == '?' || Some(&c) == t.get(ti) => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((star_pi, star_ti)) => {
                    pi = star_pi + 1;
                    ti = star_ti + 1;
                    star = Some((star_pi, star_ti + 1));
                }
                None => return false,
            },
        }
    }
    while p.get(pi) == Some(&'*') {
        pi += 1;
    }
    pi == p.len()
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            cross_family: true,
            required_on: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectConfig {
    #[serde(default = "default_work_items_dir")]
    pub work_items_dir: String,
    #[serde(default = "default_trailer")]
    pub trailer: String,
    #[serde(default = "default_base_branch")]
    pub base_branch: String,
    #[serde(default = "default_finish_mode")]
    pub finish_mode: FinishMode,
    #[serde(default = "default_metrics_file")]
    pub metrics_file: String,
    pub gate: Option<GateConfig>,
    #[serde(default)]
    pub review: ReviewConfig,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            work_items_dir: default_work_items_dir(),
            trailer: default_trailer(),
            base_branch: default_base_branch(),
            finish_mode: default_finish_mode(),
            metrics_file: default_metrics_file(),
            gate: None,
            review: ReviewConfig::default(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_work_items_dir() -> String {
    "docs/work-items".to_string()
}

fn default_trailer() -> String {
    "Work-Item".to_string()
}

fn default_base_branch() -> String {
    "main".to_string()
}

fn default_finish_mode() -> FinishMode {
    FinishMode::Merge
}

fn default_metrics_file() -> String {
    ".kalibr/deliveries.jsonl".to_string()
}

impl ProjectConfig {
    /// Load and validate `.delivery.toml` from `repo_root`.
    pub fn load(repo_root: &Path) -> Result<Self> {
        let path = repo_root.join(CONFIG_FILE_NAME);
        if !path.is_file() {
            return Err(Error::ConfigNotFound { path });
        }
        let raw = fs::read_to_string(&path).map_err(|source| Error::ReadFile {
            path: path.clone(),
            source,
        })?;
        let config: Self = toml::from_str(&raw).map_err(|source| Error::InvalidToml {
            path: path.clone(),
            source: Box::new(source),
        })?;
        config.validate(&path)?;
        Ok(config)
    }

    /// Initialize `.delivery.toml` and the work-items directory in `repo_root`.
    /// Fails if `.delivery.toml` already exists unless `force` is true.
    pub fn init_in(repo_root: &Path, force: bool) -> Result<InitReport> {
        let config_path = repo_root.join(CONFIG_FILE_NAME);
        refuse_symlink_file(&config_path)?;
        if config_path.exists() && !force {
            return Err(Error::InvalidConfig {
                path: config_path,
                message: "already exists (pass --force to overwrite)".to_string(),
            });
        }

        let config = Self::default();
        let top_level = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
        let relative_dir: PathBuf = Path::new(&config.work_items_dir).components().collect();
        check_existing_ancestors(repo_root, &top_level, &relative_dir)?;

        let base_facts = query_base_branch_facts(repo_root);
        let base_branch = detect_base_branch(&base_facts);
        let probe = probe_repo_files(repo_root);
        let gate = detect_gate_command(&probe).map(str::to_string);

        let work_items_path = repo_root.join(&relative_dir);
        fs::create_dir_all(&work_items_path).map_err(|source| Error::WriteFile {
            path: work_items_path.clone(),
            source,
        })?;

        let rendered = render_config_template(&base_branch, gate.as_deref());
        fs::write(&config_path, rendered).map_err(|source| Error::WriteFile {
            path: config_path.clone(),
            source,
        })?;

        Ok(InitReport {
            config_path,
            work_items_path,
            base_branch,
            gate,
        })
    }

    fn validate(&self, path: &Path) -> Result<()> {
        if let Some(problem) = crate::work_item::work_items_dir_problem(&self.work_items_dir) {
            return Err(Error::InvalidConfig {
                path: path.to_path_buf(),
                message: problem,
            });
        }
        if !crate::git::is_valid_trailer_token(&self.trailer) {
            return Err(Error::InvalidConfig {
                path: path.to_path_buf(),
                message: "`trailer` must be a single Git trailer token matching ^[A-Za-z0-9][A-Za-z0-9-]*$"
                    .to_string(),
            });
        }
        if self.base_branch.trim().is_empty() {
            return Err(Error::InvalidConfig {
                path: path.to_path_buf(),
                message: "`base_branch` must not be empty".to_string(),
            });
        }
        if let Some(gate) = &self.gate
            && gate.command.trim().is_empty()
        {
            return Err(Error::InvalidConfig {
                path: path.to_path_buf(),
                message: "`gate.command` must not be empty when `[gate]` is set".to_string(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InitReport {
    pub config_path: PathBuf,
    pub work_items_path: PathBuf,
    pub base_branch: String,
    pub gate: Option<String>,
}

/// Pure file facts used by [`detect_gate_command`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GateProbe {
    pub has_cargo_toml: bool,
    pub package_json: Option<String>,
    pub has_pnpm_lock: bool,
    pub has_yarn_lock: bool,
    pub has_bun_lock: bool,
    pub has_package_lock: bool,
    pub has_go_mod: bool,
    pub pyproject_toml: Option<String>,
}

/// Detect the repository's base branch from Git facts:
/// `refs/remotes/origin/HEAD` target, else local `main`, else local `master`,
/// else current branch, else `"main"`.
pub fn detect_base_branch(facts: &BaseBranchFacts) -> String {
    if let Some(target) = facts
        .origin_head_ref
        .as_deref()
        .and_then(|r| r.trim().strip_prefix("refs/remotes/origin/"))
        .filter(|name| !name.is_empty() && *name != "HEAD")
    {
        return target.to_string();
    }
    if facts.local_branches.iter().any(|b| b == "main") {
        return "main".to_string();
    }
    if facts.local_branches.iter().any(|b| b == "master") {
        return "master".to_string();
    }
    if let Some(current) = facts
        .current_branch
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        return current.to_string();
    }
    "main".to_string()
}

/// Detect a default quality gate command from repository manifest files and lockfiles.
pub fn detect_gate_command(probe: &GateProbe) -> Option<&'static str> {
    if probe.has_cargo_toml {
        return Some("cargo test");
    }
    if probe
        .package_json
        .as_deref()
        .is_some_and(has_package_json_test_script)
    {
        if probe.has_pnpm_lock {
            return Some("pnpm test");
        }
        if probe.has_yarn_lock {
            return Some("yarn test");
        }
        if probe.has_bun_lock {
            return Some("bun test");
        }
        // `package-lock.json` or no lockfile defaults to `npm test`.
        let _ = probe.has_package_lock;
        return Some("npm test");
    }
    if probe.has_go_mod {
        return Some("go test ./...");
    }
    if probe
        .pyproject_toml
        .as_deref()
        .is_some_and(has_pyproject_pytest_table)
    {
        return Some("pytest");
    }
    None
}

const NPM_DEFAULT_TEST_STUB: &str = "echo \"Error: no test specified\" && exit 1";

fn has_package_json_test_script(raw: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    val.get("scripts")
        .and_then(|scripts| scripts.get("test"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .is_some_and(|cmd| !cmd.is_empty() && cmd != NPM_DEFAULT_TEST_STUB)
}

fn has_pyproject_pytest_table(raw: &str) -> bool {
    let Ok(val) = toml::from_str::<toml::Value>(raw) else {
        return false;
    };
    val.get("tool")
        .and_then(|tool| tool.get("pytest"))
        .is_some_and(toml::Value::is_table)
}

fn probe_repo_files(repo_root: &Path) -> GateProbe {
    let read_if_file = |name: &str| {
        let path = repo_root.join(name);
        if path.is_file() {
            fs::read_to_string(path).ok()
        } else {
            None
        }
    };
    GateProbe {
        has_cargo_toml: repo_root.join("Cargo.toml").is_file(),
        package_json: read_if_file("package.json"),
        has_pnpm_lock: repo_root.join("pnpm-lock.yaml").is_file(),
        has_yarn_lock: repo_root.join("yarn.lock").is_file(),
        has_bun_lock: repo_root.join("bun.lock").is_file() || repo_root.join("bun.lockb").is_file(),
        has_package_lock: repo_root.join("package-lock.json").is_file(),
        has_go_mod: repo_root.join("go.mod").is_file(),
        pyproject_toml: read_if_file("pyproject.toml"),
    }
}

fn toml_string_literal(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

/// Render `.delivery.toml` with the detected `base_branch` and optional active `[gate]`.
pub fn render_config_template(base_branch: &str, gate_command: Option<&str>) -> String {
    let base_lit = toml_string_literal(base_branch);
    let gate_block = match gate_command {
        Some(cmd) => format!("[gate]\ncommand = {}\n", toml_string_literal(cmd)),
        None => "# [gate]\n# command = \"cargo test\"\n".to_string(),
    };
    format!(
        "# Project delivery contract for kalibr.\n\
work_items_dir = \"docs/work-items\"\n\
trailer = \"Work-Item\"\n\
base_branch = {base_lit}\n\
finish_mode = \"merge\" # \"merge\" (solo/local) or \"pr\" (team/remote PR)\n\
\n\
# The gate is the command that must pass on the working tree before `kalibr finish` commits.\n\
{gate_block}\n\
[review]\n\
cross_family = true\n\
# Globs of paths needing a cross-family review, e.g. [\"crates/*/src/**\", \"docs/*.md\"].\n\
required_on = []\n"
    )
}

/// Marker-delimited agent workflow block written by `kalibr init --agents`.
pub fn kalibr_agents_section() -> &'static str {
    concat!(
        "<!-- kalibr:start -->\n",
        "## Delivery workflow (kalibr)\n",
        "\n",
        "- Pick work with `kalibr ready` and read its spec with `kalibr show <ID>`.\n",
        "- Implement on a branch and do NOT commit.\n",
        "- Run `kalibr gate` until it passes.\n",
        "- Get a review from another model family and record it with `kalibr review record`.\n",
        "- Delivery is done by the host with `kalibr finish <ID> -m \"<conventional commit>\"` (one commit; never commit or merge by hand).\n",
        "<!-- kalibr:end -->",
    )
}

struct MarkerSpan {
    start: usize,
    end: usize,
}

fn parse_agents_fence(line: &str) -> Option<(u8, usize)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let after = &line[leading_spaces..];
    let first = *after.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let run_len = after.bytes().take_while(|&b| b == first).count();
    if run_len < 3 {
        return None;
    }
    let info = &after[run_len..];
    if first == b'`' && info.as_bytes().contains(&b'`') {
        return None;
    }
    Some((first, run_len))
}

fn is_closing_agents_fence(line: &str, fence_char: u8, open_len: usize) -> bool {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return false;
    }
    let after = &line[leading_spaces..];
    let run_len = after.bytes().take_while(|&b| b == fence_char).count();
    run_len >= open_len && after[run_len..].bytes().all(|b| b == b' ' || b == b'\t')
}

fn find_standalone_markers(path: &Path, text: &str) -> Result<(Vec<MarkerSpan>, Vec<MarkerSpan>)> {
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    let mut open_fence: Option<(u8, usize)> = None;
    let mut offset = 0usize;

    for raw_line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let without_lf = raw_line.strip_suffix('\n').unwrap_or(raw_line);
        let content = without_lf.strip_suffix('\r').unwrap_or(without_lf);
        let content_end = line_start + content.len();

        if let Some((ch, open_len)) = open_fence {
            if is_closing_agents_fence(content, ch, open_len) {
                open_fence = None;
            }
            continue;
        }
        if let Some(fence) = parse_agents_fence(content) {
            open_fence = Some(fence);
            continue;
        }

        // Only match markers at column 0 (no leading whitespace; trailing spaces/tabs allowed).
        let trimmed_end = content.trim_end_matches([' ', '\t']);
        if trimmed_end == AGENTS_START_MARKER {
            starts.push(MarkerSpan {
                start: line_start,
                end: content_end,
            });
        } else if trimmed_end == AGENTS_END_MARKER {
            ends.push(MarkerSpan {
                start: line_start,
                end: content_end,
            });
        }
    }

    if open_fence.is_some() {
        return Err(Error::InvalidConfig {
            path: path.to_path_buf(),
            message: "unclosed fenced code block in AGENTS.md".to_string(),
        });
    }

    Ok((starts, ends))
}

/// Pure transformation for `AGENTS.md`: inserts or replaces the standalone marker-delimited
/// kalibr section outside fenced code blocks without touching any bytes outside the markers,
/// preserving CRLF line endings when present.
pub fn render_agents_md(path: &Path, existing: Option<&str>) -> Result<String> {
    let base_section = kalibr_agents_section();
    let Some(text) = existing else {
        return Ok(format!("{base_section}\n"));
    };

    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let section = if eol == "\r\n" {
        base_section.replace('\n', "\r\n")
    } else {
        base_section.to_string()
    };

    let (starts, ends) = find_standalone_markers(path, text)?;
    match (starts.as_slice(), ends.as_slice()) {
        ([], []) => {
            if text.is_empty() {
                Ok(format!("{section}{eol}"))
            } else if text.ends_with("\r\n\r\n") || text.ends_with("\n\n") {
                Ok(format!("{text}{section}{eol}"))
            } else if text.ends_with("\r\n") || text.ends_with('\n') {
                Ok(format!("{text}{eol}{section}{eol}"))
            } else {
                Ok(format!("{text}{eol}{eol}{section}{eol}"))
            }
        }
        ([start], [end]) if end.start > start.end => {
            let mut out = String::with_capacity(text.len() + section.len());
            out.push_str(&text[..start.start]);
            out.push_str(&section);
            out.push_str(&text[end.end..]);
            Ok(out)
        }
        _ => Err(Error::InvalidConfig {
            path: path.to_path_buf(),
            message: format!(
                "malformed kalibr markers in AGENTS.md (expected `{AGENTS_START_MARKER}` before `{AGENTS_END_MARKER}`)"
            ),
        }),
    }
}

/// Create or idempotently update `AGENTS.md` in `repo_root` with the kalibr workflow section.
pub fn upsert_agents_md(repo_root: &Path) -> Result<PathBuf> {
    let path = repo_root.join(AGENTS_FILE_NAME);
    refuse_symlink_file(&path)?;
    let existing = match fs::read_to_string(&path) {
        Ok(content) => Some(content),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(source) => return Err(Error::ReadFile { path, source }),
    };
    let rendered = render_agents_md(&path, existing.as_deref())?;
    fs::write(&path, rendered).map_err(|source| Error::WriteFile {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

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
        assert_eq!(loaded.ok(), Some(ProjectConfig::default()));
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
            Some(ProjectConfig::default())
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
                "package.json with package-lock.json -> npm test",
                GateProbe {
                    package_json: pkg_with_test.clone(),
                    has_package_lock: true,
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
                    pyproject_toml: Some(
                        "[tool.pytest.ini_options]\naddopts = \"-q\"\n".to_string(),
                    ),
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
                    pyproject_toml: Some(
                        "[project]\ndescription = \"[tool.pytest]\"\n".to_string(),
                    ),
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
                command: "cargo test".to_string()
            })
        );
        assert_eq!(parsed.metrics_file, ".kalibr/deliveries.jsonl");
    }

    #[test]
    fn agents_section_is_at_most_ten_lines_and_upsert_is_idempotent() {
        let section = kalibr_agents_section();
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
        assert!(updated.starts_with(
            "# Project Rules\r\nKeep things simple.\r\n\r\n<!-- kalibr:start -->\r\n"
        ));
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
            render_agents_md(&agents_path, Some(inline_bad)),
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
            render_agents_md(&agents_path, Some(unclosed_fence)),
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
            let res = render_agents_md(&agents_path, Some(bad));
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
            let toml = format!("{key} = \"{value}\"\n");
            assert!(fs::write(&path, toml).is_ok());
            assert!(
                matches!(
                    ProjectConfig::load(root.path()),
                    Err(Error::InvalidConfig { .. })
                ),
                "{key}={value:?} must be rejected"
            );
        }
        let ok_toml = "trailer = \"Closes-Item2\"\nwork_items_dir = \"backlog/items\"\n";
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
                    command: "cargo test --workspace".to_string()
                })
            );
            assert_eq!(cfg.review.required_on, vec!["crates/core/**".to_string()]);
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
        };
        assert!(review_cfg.matches_path("crates/core/src/lib.rs"));
        assert!(review_cfg.matches_path("Cargo.toml"));
        assert!(!review_cfg.matches_path("crates/cli/src/main.rs"));
    }
}
