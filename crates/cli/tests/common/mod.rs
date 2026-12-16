//! Shared test harness for `kalibr` CLI integration tests.
//!
//! # Semantics
//! - **Allocation & cleanup**: [`TempDir::new`] allocates an exclusive directory under
//!   `std::env::temp_dir()` via `fs::create_dir` (retrying on `ErrorKind::AlreadyExists`)
//!   and removes it recursively on [`Drop`]. [`TempRepo`] owns a [`TempDir`] base containing
//!   `<base>/repo` (the worktree root) and an empty `<base>/gitconfig` outside the worktree.
//! - **Default branch**: [`TempRepo::new`] initializes the repository with `git init -q --template= -b main`,
//!   so the initial branch is always `main`.
//! - **Identity & repo-local config**: [`TempRepo::new`] creates an empty `<base>/hooks` directory
//!   (exposed via [`TempRepo::hooks_dir`]) and writes repo-local settings directly into
//!   `.git/config`: `user.name = "Kalibr Test"`, `user.email = "test@example.invalid"`,
//!   `commit.gpgsign = false`, `core.hooksPath = "<base>/hooks"`, `core.excludesFile` and
//!   `core.attributesFile` pointing at the empty sibling `<base>/gitconfig`, `core.autocrlf = false`,
//!   `core.safecrlf = false`, `maintenance.auto = false` and `gc.auto = 0` (no detached
//!   `git maintenance run --auto` after commits and merges), and on Unix `core.fileMode = true` and `core.symlinks = true`.
//! - **Global/system config neutralization**: [`git_command`] and [`kalibr_command`] always run
//!   [`kalibr_core::git::scrub_git_env`], remove `GIT_TEMPLATE_DIR` and `GIT_DEFAULT_REF_FORMAT`,
//!   and set `GIT_CONFIG_NOSYSTEM=1`. [`kalibr`] and [`kalibr_command`] accept any [`Fixture`]:
//!   [`TempRepo`] and [`TempRepo::at`] pass the repo's explicit empty `<base>/gitconfig` via
//!   `GIT_CONFIG_GLOBAL`, while [`TempDir`] (and raw [`Path`]s) pass `GIT_CONFIG_GLOBAL=""`.
//! - **`write_item(id, frontmatter_extra, body)`**: writes `docs/work-items/<id>.md` with default
//!   frontmatter lines `id = "<id>"`, `title = "Title of <id>"`, and `priority = "p0"` (omitting
//!   default `title` or `priority` if `frontmatter_extra` already defines that key), appends
//!   `frontmatter_extra` (ensuring a trailing newline when non-empty), closes with `+++\n\n`,
//!   and appends `body`.
//! - **`git` / `commit_all`**: [`TempRepo::git`] runs `git -C <root>` with the scrubbed env,
//!   panics with stderr on failure, and returns stdout with trailing whitespace trimmed.
//!   [`TempRepo::commit_all`] stages all changes (`git add -A`), commits with `--allow-empty`,
//!   and returns the full `HEAD` commit OID.
//! - **`kalibr(fixture, args)`**: runs `CARGO_BIN_EXE_kalibr --repo <fixture.cwd()> <args>` with
//!   a hermetic, scrubbed environment and returns [`Output`]. Accepts `&TempRepo`, `&TempDir`,
//!   `repo.at(path)`, `&Path`, or `&PathBuf`.

#![allow(dead_code)]

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use kalibr_core::config::CONFIG_FILE_NAME;
use kalibr_core::git::{git_program, scrub_git_env};
use serde_json::Value;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Model families for the scenarios: `[review.families]` is required whenever `cross_family` is
/// on (the default), and `write_config` adds it so a scenario states only what it is about.
const TEST_FAMILIES: &str = "
[review.families]
anthropic = [\"claude\", \"anthropic\"]
openai = [\"gpt\", \"codex\", \"openai\"]
google = [\"gemini\"]
";

/// `toml` with [`TEST_FAMILIES`] appended unless it declares its own table.
fn with_test_families(toml: &str) -> String {
    if toml.contains("[review.families]") {
        toml.to_string()
    } else {
        format!("{toml}\n{TEST_FAMILIES}")
    }
}

/// Exclusively allocated temporary directory under `std::env::temp_dir()`, removed on drop.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Create a new unique directory `<tmp>/kalibr-<prefix>-<pid>-<seq>`.
    pub fn new(prefix: &str) -> Self {
        loop {
            let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("kalibr-{prefix}-{}-{seq}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => panic!("cannot create temp dir {}: {err}", path.display()),
            }
        }
    }

    /// Absolute path to this temporary directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Write `contents` to `<dir>/<rel>`, creating parent directories as needed.
    pub fn write(&self, rel: &str, contents: &str) {
        let target = self.path.join(rel);
        if let Some(parent) = target.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            panic!("cannot create dir {}: {err}", parent.display());
        }
        if let Err(err) = fs::write(&target, contents) {
            panic!("cannot write {}: {err}", target.display());
        }
    }

    /// Write `.delivery.toml` in this directory (with [`TEST_FAMILIES`] unless it declares
    /// `[review.families]`).
    pub fn write_config(&self, toml: &str) {
        self.write(CONFIG_FILE_NAME, &with_test_families(toml));
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Apply standard test environment isolation to `cmd`.
fn isolate_command(cmd: &mut Command) {
    scrub_git_env(cmd);
    cmd.env_remove("GIT_TEMPLATE_DIR");
    cmd.env_remove("GIT_DEFAULT_REF_FORMAT");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    cmd.env("GIT_CONFIG_GLOBAL", "");
}

/// Construct a `git` [`Command`] with [`scrub_git_env`] applied and system/global config
/// neutralized.
pub fn git_command() -> Command {
    let mut cmd = Command::new(git_program());
    isolate_command(&mut cmd);
    cmd
}

/// Target directory and optional empty global gitconfig for [`kalibr`] / [`kalibr_command`].
pub trait Fixture {
    fn cwd(&self) -> &Path;
    fn git_config(&self) -> Option<&Path>;
}

impl<T: Fixture + ?Sized> Fixture for &T {
    fn cwd(&self) -> &Path {
        (**self).cwd()
    }

    fn git_config(&self) -> Option<&Path> {
        (**self).git_config()
    }
}

impl Fixture for TempDir {
    fn cwd(&self) -> &Path {
        self.path()
    }

    fn git_config(&self) -> Option<&Path> {
        None
    }
}

impl Fixture for Path {
    fn cwd(&self) -> &Path {
        self
    }

    fn git_config(&self) -> Option<&Path> {
        None
    }
}

impl Fixture for PathBuf {
    fn cwd(&self) -> &Path {
        self.as_path()
    }

    fn git_config(&self) -> Option<&Path> {
        None
    }
}

/// Alternate target directory (e.g. a subdirectory or sibling linked worktree) paired with a
/// [`TempRepo`]'s empty `<base>/gitconfig`.
pub struct RepoDir {
    path: PathBuf,
    gitconfig: PathBuf,
}

impl Fixture for RepoDir {
    fn cwd(&self) -> &Path {
        &self.path
    }

    fn git_config(&self) -> Option<&Path> {
        Some(&self.gitconfig)
    }
}

/// Construct a `kalibr` [`Command`] targeting `fixture` with a hermetic, scrubbed environment
/// (`scrub_git_env`, `GIT_CONFIG_NOSYSTEM=1`, and `GIT_CONFIG_GLOBAL` set to the fixture's empty
/// gitconfig or `""`).
pub fn kalibr_command(fixture: impl Fixture) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kalibr"));
    isolate_command(&mut cmd);
    if let Some(gitconfig) = fixture.git_config() {
        cmd.env("GIT_CONFIG_GLOBAL", gitconfig);
    }
    cmd.arg("--repo").arg(fixture.cwd());
    cmd
}

/// Run `CARGO_BIN_EXE_kalibr --repo <fixture.cwd()> <args>` with a hermetic, scrubbed environment.
pub fn kalibr(fixture: impl Fixture, args: &[&str]) -> Output {
    match kalibr_command(fixture).args(args).output() {
        Ok(out) => out,
        Err(err) => panic!("failed to run kalibr {args:?}: {err}"),
    }
}

/// Parse stdout of a `kalibr --json` invocation as a single JSON [`Value`].
pub fn parse_json(out: &Output) -> Value {
    match serde_json::from_slice(&out.stdout) {
        Ok(val) => val,
        Err(err) => panic!(
            "stdout is not valid JSON ({err}): {}",
            String::from_utf8_lossy(&out.stdout)
        ),
    }
}

/// Isolated temporary Git repository (`<base>/repo`) on branch `main`, removed on drop.
pub struct TempRepo {
    base: TempDir,
    root: PathBuf,
    hooks: PathBuf,
    gitconfig: PathBuf,
}

impl TempRepo {
    /// Create a fresh Git repository on branch `main` with local test identity and neutralized
    /// global/system config.
    pub fn new() -> Self {
        let base = TempDir::new("cli-repo");
        let root = base.path().join("repo");
        if let Err(err) = fs::create_dir(&root) {
            panic!("cannot create repo root {}: {err}", root.display());
        }
        let hooks = base.path().join("hooks");
        if let Err(err) = fs::create_dir(&hooks) {
            panic!("cannot create hooks dir {}: {err}", hooks.display());
        }
        let gitconfig = base.path().join("gitconfig");
        if let Err(err) = fs::write(&gitconfig, "") {
            panic!(
                "cannot create empty gitconfig {}: {err}",
                gitconfig.display()
            );
        }

        let repo = Self {
            base,
            root,
            hooks,
            gitconfig,
        };
        repo.git(&["init", "-q", "--template=", "-b", "main"]);

        let Some(empty_str) = repo.gitconfig.to_str() else {
            panic!("non-UTF-8 temp path: {}", repo.gitconfig.display());
        };
        let empty_escaped = empty_str.replace('\\', "\\\\");
        let Some(hooks_str) = repo.hooks.to_str() else {
            panic!("non-UTF-8 temp path: {}", repo.hooks.display());
        };
        let hooks_escaped = hooks_str.replace('\\', "\\\\");
        let mut local_cfg = format!(
            "\n[user]\n\tname = Kalibr Test\n\temail = test@example.invalid\n\
             [commit]\n\tgpgsign = false\n\
             [core]\n\thooksPath = \"{hooks_escaped}\"\n\
             \texcludesFile = \"{empty_escaped}\"\n\tattributesFile = \"{empty_escaped}\"\n\
             \tautocrlf = false\n\tsafecrlf = false\n\
             [maintenance]\n\tauto = false\n[gc]\n\tauto = 0\n"
        );
        if cfg!(unix) {
            local_cfg.push_str("\tfileMode = true\n\tsymlinks = true\n");
        }
        let config_path = repo.root.join(".git/config");
        let existing = fs::read_to_string(&config_path).unwrap_or_default();
        if let Err(err) = fs::write(&config_path, format!("{existing}{local_cfg}")) {
            panic!("cannot write {}: {err}", config_path.display());
        }

        repo
    }

    /// Path to the Git repository working tree root (`<base>/repo`).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path to the outer temporary directory (`<base>`).
    pub fn base(&self) -> &Path {
        self.base.path()
    }

    /// Path to the repo's empty hooks directory (`<base>/hooks`), configured as `core.hooksPath`.
    pub fn hooks_dir(&self) -> &Path {
        &self.hooks
    }

    /// Path to the empty sibling gitconfig file (`<base>/gitconfig`).
    pub fn git_config_path(&self) -> PathBuf {
        self.gitconfig.clone()
    }

    /// Pair an alternate target path (e.g. a subdirectory or linked worktree) with this repo's
    /// empty `<base>/gitconfig` for [`kalibr`] / [`kalibr_command`].
    pub fn at(&self, path: impl AsRef<Path>) -> RepoDir {
        RepoDir {
            path: path.as_ref().to_path_buf(),
            gitconfig: self.gitconfig.clone(),
        }
    }

    fn git_command_in(&self, dir: &Path) -> Command {
        let mut cmd = git_command();
        cmd.env("GIT_CONFIG_GLOBAL", self.git_config_path())
            .arg("-C")
            .arg(dir);
        cmd
    }

    /// Run `git -C <root> <args>` with a scrubbed env and return raw [`Output`].
    pub fn try_git(&self, args: &[&str]) -> Output {
        self.try_git_in(&self.root, args)
    }

    /// Run `git -C <dir> <args>` with a scrubbed env and return raw [`Output`].
    pub fn try_git_in(&self, dir: &Path, args: &[&str]) -> Output {
        match self.git_command_in(dir).args(args).output() {
            Ok(out) => out,
            Err(err) => panic!("failed to spawn git {args:?} in {}: {err}", dir.display()),
        }
    }

    /// Run `git -C <root> <args>` with a scrubbed env; panics with stderr on failure and returns
    /// stdout with trailing whitespace trimmed.
    pub fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.root, args)
    }

    /// Run `git -C <dir> <args>` with a scrubbed env; panics with stderr on failure and returns
    /// stdout with trailing whitespace trimmed.
    pub fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.try_git_in(dir, args);
        assert!(
            out.status.success(),
            "git {args:?} failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// Write `contents` to `<root>/<rel>`, creating parent directories as needed.
    pub fn write(&self, rel: &str, contents: &str) {
        let target = self.root.join(rel);
        if let Some(parent) = target.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            panic!("cannot create dir {}: {err}", parent.display());
        }
        if let Err(err) = fs::write(&target, contents) {
            panic!("cannot write {}: {err}", target.display());
        }
    }

    /// Write `.delivery.toml` at the repository root (with [`TEST_FAMILIES`] unless it declares
    /// `[review.families]`).
    pub fn write_config(&self, toml: &str) {
        self.write(CONFIG_FILE_NAME, &with_test_families(toml));
    }

    /// Write `docs/work-items/<id>.md` with default `id`, `title` and `priority = "p0"`
    /// frontmatter, appending `frontmatter_extra` (skipping default `title` / `priority` if
    /// overridden in `frontmatter_extra`), followed by `body`.
    pub fn write_item(&self, id: &str, frontmatter_extra: &str, body: &str) {
        let mut content = format!("+++\nid = \"{id}\"\n");
        if !frontmatter_has_key(frontmatter_extra, "title") {
            content.push_str(&format!("title = \"Title of {id}\"\n"));
        }
        if !frontmatter_has_key(frontmatter_extra, "priority") {
            content.push_str("priority = \"p0\"\n");
        }
        if !frontmatter_extra.is_empty() {
            content.push_str(frontmatter_extra);
            if !frontmatter_extra.ends_with('\n') {
                content.push('\n');
            }
        }
        content.push_str("+++\n\n");
        content.push_str(body);
        self.write(&format!("docs/work-items/{id}.md"), &content);
    }

    /// Stage all changes (`git add -A`), commit with `message`, and return the commit OID.
    pub fn commit_all(&self, message: &str) -> String {
        self.commit_all_in(&self.root, message)
    }

    /// Stage all changes and commit in `dir`, returning the commit OID.
    pub fn commit_all_in(&self, dir: &Path, message: &str) -> String {
        self.git_in(dir, &["add", "-A"]);
        self.commit_empty_in(dir, message)
    }

    /// Create an empty commit on `HEAD` without staging files, returning the commit OID.
    pub fn commit_empty(&self, message: &str) -> String {
        self.commit_empty_in(&self.root, message)
    }

    /// Create an empty commit in `dir` without staging files, returning the commit OID.
    pub fn commit_empty_in(&self, dir: &Path, message: &str) -> String {
        self.git_in(dir, &["commit", "-q", "--allow-empty", "-m", message]);
        if let Ok(head) = fs::read_to_string(dir.join(".git/HEAD"))
            && let Some(ref_name) = head.trim().strip_prefix("ref: ")
            && let Ok(oid) = fs::read_to_string(dir.join(".git").join(ref_name))
        {
            let oid = oid.trim();
            if oid.len() >= 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
                return oid.to_string();
            }
        }
        self.git_in(dir, &["rev-parse", "HEAD"])
    }
}

impl Default for TempRepo {
    fn default() -> Self {
        Self::new()
    }
}

impl AsRef<Path> for TempRepo {
    fn as_ref(&self) -> &Path {
        self.root()
    }
}

impl Fixture for TempRepo {
    fn cwd(&self) -> &Path {
        self.root()
    }

    fn git_config(&self) -> Option<&Path> {
        Some(&self.gitconfig)
    }
}

fn frontmatter_has_key(extra: &str, key: &str) -> bool {
    extra.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed
            .strip_prefix(key)
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    })
}

/// Escape `value` as a TOML basic string literal.
pub fn toml_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Normalize CRLF (`\r\n`) to LF (`\n`) on Windows; on Unix return bytes unchanged so
/// unexpected `\r\n` emissions still fail exact assertions.
#[cfg(not(windows))]
pub fn normalize_newlines(s: &str) -> String {
    s.to_string()
}

/// Normalize CRLF (`\r\n`) to LF (`\n`) on Windows; on Unix return bytes unchanged so
/// unexpected `\r\n` emissions still fail exact assertions.
#[cfg(windows)]
pub fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n")
}

#[cfg(not(windows))]
fn escape_sh_single(text: &str) -> String {
    text.replace('\'', "'\\''")
}

/// Shell command that writes a single line `text` to stdout.
/// Callers must pass single-line text without `cmd` metacharacters (`&|<>()%^"`).
#[cfg(not(windows))]
pub fn gate_cmd_stdout(text: &str) -> String {
    format!("printf '%s\\n' '{}'", escape_sh_single(text))
}

/// Shell command that writes a single line `text` to stdout.
/// Callers must pass single-line text without `cmd` metacharacters (`&|<>()%^"`).
#[cfg(windows)]
pub fn gate_cmd_stdout(text: &str) -> String {
    format!("echo {text}")
}

/// Shell command that writes a single line `text` to stderr.
/// Callers must pass single-line text without `cmd` metacharacters (`&|<>()%^"`).
#[cfg(not(windows))]
pub fn gate_cmd_stderr(text: &str) -> String {
    format!("printf '%s\\n' '{}' >&2", escape_sh_single(text))
}

/// Shell command that writes a single line `text` to stderr.
/// Callers must pass single-line text without `cmd` metacharacters (`&|<>()%^"`).
#[cfg(windows)]
pub fn gate_cmd_stderr(text: &str) -> String {
    format!(">&2 echo {text}")
}

/// Shell command that exits with `code`.
#[cfg(not(windows))]
pub fn gate_cmd_exit(code: i32) -> String {
    format!("exit {code}")
}

/// Shell command that exits with `code`.
#[cfg(windows)]
pub fn gate_cmd_exit(code: i32) -> String {
    format!("exit /b {code}")
}

/// Join sequential shell commands without trailing whitespace before `&` on Windows.
#[cfg(not(windows))]
pub fn gate_cmd_seq(commands: &[&str]) -> String {
    commands.join("; ")
}

/// Join sequential shell commands without trailing whitespace before `&` on Windows.
#[cfg(windows)]
pub fn gate_cmd_seq(commands: &[&str]) -> String {
    commands.join("& ")
}

/// Shell command that prints `var`'s value if defined and non-empty, or `fallback` otherwise.
#[cfg(not(windows))]
pub fn gate_cmd_env_or(var: &str, fallback: &str) -> String {
    format!(
        "if [ -n \"${{{var}:-}}\" ]; then printf '%s\\n' \"${var}\"; else printf '%s\\n' '{}'; fi",
        escape_sh_single(fallback)
    )
}

/// Shell command that prints `var`'s value if defined and non-empty, or `fallback` otherwise.
#[cfg(windows)]
pub fn gate_cmd_env_or(var: &str, fallback: &str) -> String {
    format!("if defined {var} (echo %{var}%) else (echo {fallback})")
}
