use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::git::{
    BaseBranchFacts, check_existing_ancestors, query_base_branch_facts, refuse_symlink_file,
};

pub const CONFIG_FILE_NAME: &str = ".delivery.toml";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FinishMode {
    /// Solo / direct integration workflow: rebase -> gate -> commit/merge on base_branch.
    Merge,
    /// Team workflow: rebase -> gate -> commit with trailer -> push branch / open PR.
    Pr,
}

/// `[gate] run_by`: who runs the gate. `Host` tells agents (workflow text, MCP tools) not to run
/// it: the host runs it once, in `kalibr finish`. The `kalibr gate` command and `finish` do not
/// depend on it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GateRunBy {
    /// Agents run `kalibr gate` while implementing (default).
    #[default]
    Agent,
    /// Only the host runs the gate, in `kalibr finish`.
    Host,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateConfig {
    /// Shell command executed from repo root. Supports `{{base}}` placeholder.
    pub command: String,
    /// Who runs the gate; absent means [`GateRunBy::Agent`].
    #[serde(default)]
    pub run_by: GateRunBy,
}

/// `[commit]`: what finish checks about the delivery commit it creates.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitConfig {
    /// Shell command run like the gate; it receives the exact delivery message (trailers
    /// included) on stdin and refuses it by exiting non-zero. Absent: no check.
    #[serde(default)]
    pub message_check: Option<String>,
}

/// `[finish] behind_base`: what `finish` does when the base moved ahead of the branch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BehindBase {
    /// Refuse with `behind_base` (default): finish never moves the branch.
    #[default]
    Refuse,
    /// Serialize finishes per repository and fast-forward a lot that has no commit of its own
    /// to the base before the gate.
    CatchUp,
}

/// `[finish]`: how finish treats a base that moved ahead of the branch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishConfig {
    #[serde(default)]
    pub behind_base: BehindBase,
}

/// `[review.families]`: family name -> lowercase token prefixes. kalibr ships no model names;
/// the repository names its families.
pub type FamilyTable = BTreeMap<String, Vec<String>>;

/// The starter `[review.families]` table `kalibr init` writes. The o-series (`o1`, `o3-mini`,
/// `o4mini`) is expressed as the prefixes `o1`, `o3`, `o4`; being prefixes they also match
/// `o10`, so list longer tokens (`o1mini`) instead when that matters.
pub const STARTER_FAMILIES_TOML: &str = "\
[review.families]
anthropic = [\"claude\", \"anthropic\", \"opus\", \"sonnet\", \"haiku\", \"fable\"]
openai = [\"gpt\", \"openai\", \"chatgpt\", \"codex\", \"o1\", \"o3\", \"o4\"]
google = [\"gemini\", \"gemma\", \"google\", \"antigravity\"]
";

/// [`STARTER_FAMILIES_TOML`] as a table, for unit tests that need a working family table.
#[cfg(test)]
pub(crate) fn starter_families() -> FamilyTable {
    #[derive(Deserialize)]
    struct Document {
        review: ReviewConfig,
    }
    match toml::from_str::<Document>(STARTER_FAMILIES_TOML) {
        Ok(document) => document.review.families,
        Err(err) => panic!("the starter table must parse: {err}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewConfig {
    /// Encourage or require a reviewer from a different model family than the implementer.
    #[serde(default = "default_true")]
    pub cross_family: bool,
    /// Repo-relative globs for shared contracts where cross-family review is required.
    #[serde(default)]
    pub required_on: Vec<String>,
    /// Model families: name -> token prefixes (`[review.families]`). Required when
    /// `cross_family` is on.
    #[serde(default)]
    pub families: FamilyTable,
}

impl ReviewConfig {
    /// What is wrong with the review settings, if anything.
    fn problem(&self) -> Option<String> {
        if self.cross_family && self.families.is_empty() {
            return Some(format!(
                "`cross_family = true` needs a `[review.families]` table: kalibr ships no model \
names, the repository declares which model names belong to which family. Add it to \
.delivery.toml (adjust the prefixes to your models), or set `cross_family = false`:\n\n{STARTER_FAMILIES_TOML}"
            ));
        }
        for (name, prefixes) in &self.families {
            let valid_name = name
                .starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c));
            if !valid_name {
                return Some(format!(
                    "`review.families` name `{name}` must match ^[a-z0-9][a-z0-9._-]*$"
                ));
            }
            if prefixes.is_empty() {
                return Some(format!(
                    "`review.families.{name}` must list at least one prefix"
                ));
            }
            if let Some(prefix) = prefixes.iter().find(|p| {
                p.is_empty() || !p.chars().all(|c| c.is_alphanumeric()) || **p != p.to_lowercase()
            }) {
                return Some(format!(
                    "`review.families.{name}` prefix `{prefix}` must be non-empty, lowercase and alphanumeric (identifiers are split on other characters)"
                ));
            }
        }
        None
    }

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
            families: FamilyTable::new(),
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
    pub commit: CommitConfig,
    #[serde(default)]
    pub finish: FinishConfig,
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
            commit: CommitConfig::default(),
            finish: FinishConfig::default(),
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
    /// `[gate] run_by`, [`GateRunBy::Agent`] when there is no `[gate]` table.
    pub fn gate_run_by(&self) -> GateRunBy {
        self.gate
            .as_ref()
            .map(|gate| gate.run_by)
            .unwrap_or_default()
    }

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
        let invalid = |message: String| Error::InvalidConfig {
            path: path.to_path_buf(),
            message,
        };
        if let Some(problem) = crate::work_item::work_items_dir_problem(&self.work_items_dir) {
            return Err(invalid(problem));
        }
        if !crate::git::is_valid_trailer_token(&self.trailer) {
            return Err(invalid(
                "`trailer` must be a single Git trailer token matching ^[A-Za-z0-9][A-Za-z0-9-]*$"
                    .to_string(),
            ));
        }
        if self.base_branch.trim().is_empty() {
            return Err(invalid("`base_branch` must not be empty".to_string()));
        }
        if let Some(gate) = &self.gate
            && gate.command.trim().is_empty()
        {
            return Err(invalid(
                "`gate.command` must not be empty when `[gate]` is set".to_string(),
            ));
        }
        if let Some(check) = &self.commit.message_check
            && check.trim().is_empty()
        {
            return Err(invalid(
                "`commit.message_check` must not be empty when set".to_string(),
            ));
        }
        if let Some(problem) = self.review.problem() {
            return Err(invalid(problem));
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
required_on = []\n\
\n\
# Model families: kalibr ships no model names. A model identifier is split on non-alphanumerics\n\
# and each token is matched by prefix against these lists; the reviewer and the implementer\n\
# must fall in different families. Add the prefix of a new model here, no kalibr release needed.\n\
{STARTER_FAMILIES_TOML}"
    )
}

mod agents;
pub use agents::{
    AGENTS_END_MARKER, AGENTS_FILE_NAME, AGENTS_START_MARKER, kalibr_agents_section,
    render_agents_md, upsert_agents_md, workflow_text,
};

#[cfg(test)]
mod tests;
