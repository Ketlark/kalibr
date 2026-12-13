mod process;
mod repo;
mod rules;

pub(crate) use process::run_git;
pub use process::{
    GIT_CONFIG_OVERRIDE_ENV, GIT_REPO_SELECTION_ENV, GitRun, git_output, git_run, git_run_stdin,
    inert_git_config, scrub_git_env,
};
pub use repo::{GitPaths, ensure_git_repo, ensure_worktree_root, git_paths, head_exists};
pub(crate) use repo::{WorktreeEntry, parse_worktrees};
pub use rules::{ScratchDir, ensure_temp_dir_outside_worktree, is_valid_trailer_token};
pub(crate) use rules::{shell_quote, validate_base_ref};
