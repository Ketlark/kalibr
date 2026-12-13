use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

pub const CONFIG_FILE_NAME: &str = ".delivery.toml";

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
        if config_path.exists() && !force {
            return Err(Error::InvalidConfig {
                path: config_path,
                message: "already exists (pass --force to overwrite)".to_string(),
            });
        }

        let config = Self::default();
        let rendered = default_config_template();
        fs::write(&config_path, rendered).map_err(|source| Error::WriteFile {
            path: config_path.clone(),
            source,
        })?;

        let work_items_path = repo_root.join(&config.work_items_dir);
        fs::create_dir_all(&work_items_path).map_err(|source| Error::WriteFile {
            path: work_items_path.clone(),
            source,
        })?;

        Ok(InitReport {
            config_path,
            work_items_path,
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
}

fn default_config_template() -> &'static str {
    r#"# Project delivery contract for kalibr.
work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
finish_mode = "merge" # "merge" (solo/local) or "pr" (team/remote PR)
metrics_file = ".kalibr/deliveries.jsonl"

# [gate]
# command = "cargo test"

[review]
cross_family = true
required_on = []
"#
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
        let template = default_config_template();
        for expected in [
            "work_items_dir = \"docs/work-items\"",
            "trailer = \"Work-Item\"",
            "base_branch = \"main\"",
            "finish_mode = \"merge\"",
            "metrics_file = \".kalibr/deliveries.jsonl\"",
            "[review]",
            "cross_family = true",
            "required_on = []",
        ] {
            assert!(
                template.contains(expected),
                "default_config_template missing {expected:?}"
            );
        }
        // Also verify `init_in` actually writes the template, not an empty file.
        let root = TempDir::new("init-template");
        assert!(ProjectConfig::init_in(root.path(), false).is_ok());
        let written = fs::read_to_string(root.path().join(CONFIG_FILE_NAME)).unwrap_or_default();
        assert_eq!(written, template);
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
}
