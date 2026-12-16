mod log;
mod process;
mod repo;
mod rules;

pub use log::{
    CommitLogEntry, DeliveryCommit, DeliveryLogEntry, NumstatEntry, TrailerCommit,
    query_commit_log, query_delivery_commits, query_delivery_log, query_trailer_commits,
    read_git_blobs,
};
pub(crate) use process::run_git;
pub use process::{
    GIT_CONFIG_OVERRIDE_ENV, GIT_REPO_SELECTION_ENV, GitRun, git_output, git_program, git_run,
    git_run_with_timeout, inert_git_config, scrub_git_env,
};
pub(crate) use repo::parse_worktrees;
pub use repo::{
    BaseBranchFacts, GitPaths, ensure_git_repo, ensure_worktree_root, git_paths, head_exists,
    open_worktree, query_base_branch_facts,
};
pub use rules::{
    IMPL_MODEL_TRAILER, IMPL_THINKING_TRAILER, REVIEW_ISSUES_TRAILER, REVIEW_ROUNDS_TRAILER,
    REVIEW_TRAILERS, REVIEW_WAIVED_TRAILER, REVIEWER_MODEL_TRAILER, REVIEWER_THINKING_TRAILER,
    ScratchDir, ensure_temp_dir_outside_worktree, is_valid_trailer_token,
};
pub(crate) use rules::{
    check_existing_ancestors, check_trailer_config, line_reason_problem, refuse_symlink_file,
    shell_quote, validate_base_ref, work_item_id_problem,
};
