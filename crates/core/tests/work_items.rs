use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Error;
use kalibr_core::git::{delivered_ids, ensure_worktree_root, head_exists, scrub_git_env};
use kalibr_core::work_item::{Board, WorkItemState};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Temporary directory (`<base>/repo` plus `<base>/gitconfig`) removed on drop.
struct TempRepo {
    base: PathBuf,
    root: PathBuf,
}

impl TempRepo {
    /// Allocate `<tmp>/kalibr-<suite>-<label>-<pid>-<seq>` exclusively (`create_dir` fails with
    /// `AlreadyExists` on a collision, in which case the next sequence number is tried). The Drop
    /// guard is only constructed once the directory is ours.
    fn allocate(label: &str) -> Self {
        loop {
            let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let base = std::env::temp_dir()
                .join(format!("kalibr-core-{label}-{}-{seq}", std::process::id()));
            match fs::create_dir(&base) {
                Ok(()) => {
                    let repo = Self {
                        root: base.join("repo"),
                        base,
                    };
                    assert!(fs::create_dir(&repo.root).is_ok());
                    // Empty global config outside the worktree (so `git add -A` never sees it).
                    assert!(fs::write(repo.base.join("gitconfig"), "").is_ok());
                    return repo;
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => panic!("cannot create {}: {err}", base.display()),
            }
        }
    }

    /// Directory layout only: no `git init`.
    fn uninitialized(label: &str) -> Self {
        let repo = Self::allocate(label);
        assert!(fs::create_dir_all(repo.root.join("docs/work-items")).is_ok());
        repo
    }

    fn new(label: &str) -> Self {
        let repo = Self::uninitialized(label);
        repo.init();
        repo
    }

    fn init(&self) {
        self.git(&["init", "-q", "--template="]);
        self.git(&["config", "user.name", "Kalibr Test"]);
        self.git(&["config", "user.email", "test@example.invalid"]);
        self.git(&["config", "commit.gpgsign", "false"]);
    }

    /// Git command isolated from the developer's environment and configuration.
    fn git_command(&self) -> Command {
        let mut cmd = Command::new("git");
        scrub_git_env(&mut cmd);
        // The env var would override the `--template=` passed to `git init`.
        cmd.env_remove("GIT_TEMPLATE_DIR");
        cmd.env_remove("GIT_DEFAULT_REF_FORMAT");
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.base.join("gitconfig"))
            .arg("-C")
            .arg(&self.root);
        cmd
    }

    fn git_out(&self, args: &[&str]) -> String {
        let Ok(out) = self.git_command().args(args).output() else {
            panic!("failed to spawn git {args:?}");
        };
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn git(&self, args: &[&str]) {
        self.git_out(args);
    }

    fn write_item(&self, id: &str, priority: &str, rank: u32, deps: &[&str]) {
        let deps = deps
            .iter()
            .map(|d| format!("\"{d}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let content = format!(
            "+++\nid = \"{id}\"\ntitle = \"Title of {id}\"\npriority = \"{priority}\"\nrank = {rank}\ndepends_on = [{deps}]\n+++\n\nBody of {id}\n"
        );
        self.write_raw(&format!("{id}.md"), &content);
    }

    fn write_raw(&self, file_name: &str, content: &str) {
        let path = self.root.join("docs/work-items").join(file_name);
        assert!(fs::write(&path, content).is_ok());
    }

    /// Write a file relative to the repository root.
    fn write_raw_at(&self, rel: &str, content: &str) {
        assert!(fs::write(self.root.join(rel), content).is_ok());
    }

    fn remove_item(&self, id: &str) {
        let path = self.root.join("docs/work-items").join(format!("{id}.md"));
        assert!(fs::remove_file(&path).is_ok());
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
    }

    fn load(&self) -> kalibr_core::error::Result<Board> {
        Board::load(&self.root, &ProjectConfig::default())
    }

    fn board(&self) -> Board {
        match self.load() {
            Ok(board) => board,
            Err(err) => panic!("board load failed: {err}"),
        }
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn ids(items: &[kalibr_core::work_item::WorkItem]) -> Vec<&str> {
    items.iter().map(|i| i.meta.id.as_str()).collect()
}

#[test]
fn unborn_head_has_no_delivered_ids() {
    let repo = TempRepo::new("unborn");
    repo.write_item("A", "p0", 1, &[]);
    assert!(matches!(head_exists(&repo.root), Ok(false)));
    assert!(matches!(
        delivered_ids(&repo.root, "Work-Item"),
        Ok(set) if set.is_empty()
    ));
    let board = repo.board();
    assert_eq!(ids(&board.items), vec!["A"]);
    assert_eq!(board.items[0].state, WorkItemState::Ready);
    assert!(board.delivered.is_empty());
}

#[test]
fn delivered_via_trailer_unblocks_dependents() {
    let repo = TempRepo::new("delivered");
    repo.write_item("A", "p0", 1, &[]);
    repo.write_item("B", "p0", 2, &["A"]);
    repo.commit("chore: seed");

    let board = repo.board();
    assert_eq!(ids(&board.ready()), vec!["A"]);
    assert_eq!(board.items[1].state, WorkItemState::Blocked);
    assert_eq!(board.items[1].unmet_dependencies, vec!["A".to_string()]);

    repo.remove_item("A");
    repo.commit("feat(core): deliver A\n\nWork-Item: A");

    let board = repo.board();
    assert_eq!(board.delivered, vec!["A".to_string()]);
    assert_eq!(ids(&board.items), vec!["B"]);
    assert_eq!(board.items[0].state, WorkItemState::Ready);
    assert!(board.items[0].unmet_dependencies.is_empty());
    assert_eq!(ids(&board.ready()), vec!["B"]);
}

#[test]
fn trailer_key_is_matched_case_insensitively_and_custom_trailer_is_honoured() {
    let repo = TempRepo::new("trailer-case");
    repo.commit("feat: one\n\nwork-item: LOWER");
    repo.commit("feat: two\n\nShip-It: CUSTOM");
    let work_item = delivered_ids(&repo.root, "Work-Item");
    assert!(matches!(&work_item, Ok(set) if set.iter().map(String::as_str).eq(["LOWER"])));
    let custom = delivered_ids(&repo.root, "Ship-It");
    assert!(matches!(&custom, Ok(set) if set.iter().map(String::as_str).eq(["CUSTOM"])));
}

#[test]
fn trailer_text_in_body_paragraph_is_not_counted() {
    let repo = TempRepo::new("body-mention");
    repo.write_item("A", "p0", 1, &[]);
    repo.write_item("B", "p0", 2, &["A"]);
    repo.commit(
        "docs: mention\n\nWork-Item: A\nthis paragraph is not a trailer block because of this line.\n\nTrailing text.",
    );
    repo.commit("docs: prose\n\nSee the convention `Work-Item: A` described above.");

    let board = repo.board();
    assert!(
        board.delivered.is_empty(),
        "delivered: {:?}",
        board.delivered
    );
    assert_eq!(ids(&board.ready()), vec!["A"]);
}

#[test]
fn blocked_items_list_unmet_dependencies_sorted() {
    let repo = TempRepo::new("blocked");
    repo.write_item("A", "p0", 1, &[]);
    repo.write_item("B", "p0", 2, &[]);
    repo.write_item("C", "p0", 3, &["B", "A"]);
    repo.commit("chore: seed");

    let board = repo.board();
    let c = match board.get("C") {
        Ok(item) => item,
        Err(err) => panic!("{err}"),
    };
    assert_eq!(c.state, WorkItemState::Blocked);
    assert_eq!(c.unmet_dependencies, vec!["A".to_string(), "B".to_string()]);
    assert_eq!(ids(&board.ready()), vec!["A", "B"]);
}

#[test]
fn unknown_dependency_is_unmet() {
    let repo = TempRepo::new("unknown-dep");
    repo.write_item("A", "p0", 1, &["GHOST"]);
    repo.commit("chore: seed");
    let board = repo.board();
    assert_eq!(board.items[0].state, WorkItemState::Blocked);
    assert_eq!(board.items[0].unmet_dependencies, vec!["GHOST".to_string()]);
    assert!(board.cycles.is_empty());
}

#[test]
fn reopened_item_with_old_trailer_stays_open_and_blocks_dependents() {
    let repo = TempRepo::new("reopened");
    repo.write_item("A", "p0", 1, &[]);
    repo.commit("feat: deliver A\n\nWork-Item: A");
    repo.write_item("B", "p0", 2, &["A"]);
    repo.commit("chore: reopen A and add B");

    let board = repo.board();
    assert_eq!(board.delivered, vec!["A".to_string()]);
    assert_eq!(ids(&board.items), vec!["A", "B"]);
    assert_eq!(board.items[0].state, WorkItemState::Ready);
    assert_eq!(board.items[1].state, WorkItemState::Blocked);
    assert_eq!(board.items[1].unmet_dependencies, vec!["A".to_string()]);
}

#[test]
fn items_are_sorted_by_priority_rank_then_id() {
    let repo = TempRepo::new("sorting");
    repo.write_item("Z", "p0", 1, &[]);
    repo.write_item("B", "p1", 1, &[]);
    repo.write_item("A", "p1", 1, &[]);
    repo.write_item("C", "p0", 0, &[]);
    repo.write_item("W", "later", 0, &[]);
    repo.write_item("P2", "p2", 5, &[]);
    repo.commit("chore: seed");
    let board = repo.board();
    assert_eq!(ids(&board.items), vec!["C", "Z", "A", "B", "P2", "W"]);
}

#[test]
fn duplicate_ids_are_rejected_with_both_paths() {
    let repo = TempRepo::new("duplicate");
    repo.write_item("A", "p0", 1, &[]);
    repo.write_raw(
        "COPY.md",
        "+++\nid = \"A\"\ntitle = \"x\"\npriority = \"p0\"\n+++\n",
    );
    match repo.load() {
        Err(Error::DuplicateWorkItem { id, first, second }) => {
            assert_eq!(id, "A");
            assert_eq!(first, Path::new("docs/work-items/A.md"));
            assert_eq!(second, Path::new("docs/work-items/COPY.md"));
        }
        other => panic!("expected DuplicateWorkItem, got {other:?}"),
    }
}

#[test]
fn stem_mismatch_is_rejected() {
    let repo = TempRepo::new("stem");
    repo.write_raw(
        "WRONG.md",
        "+++\nid = \"RIGHT\"\ntitle = \"x\"\npriority = \"p0\"\n+++\n",
    );
    assert!(matches!(repo.load(), Err(Error::InvalidWorkItem { .. })));
}

#[test]
fn invalid_frontmatter_is_rejected() {
    let repo = TempRepo::new("invalid");
    repo.write_raw("A.md", "# no frontmatter\n");
    assert!(matches!(repo.load(), Err(Error::InvalidWorkItem { .. })));
}

#[test]
fn non_markdown_files_and_directories_are_ignored() {
    let repo = TempRepo::new("ignored");
    repo.write_item("A", "p0", 1, &[]);
    repo.write_raw("notes.txt", "ignore me");
    repo.write_raw("README", "ignore me");
    assert!(fs::create_dir_all(repo.root.join("docs/work-items/nested.md")).is_ok());
    assert!(fs::create_dir_all(repo.root.join("docs/work-items/sub")).is_ok());
    repo.write_raw("sub/B.md", "not a work item");
    assert_eq!(ids(&repo.board().items), vec!["A"]);
}

#[test]
fn missing_work_items_dir_is_an_empty_backlog() {
    let repo = TempRepo::new("missing-dir");
    assert!(fs::remove_dir_all(repo.root.join("docs/work-items")).is_ok());
    let board = repo.board();
    assert!(board.items.is_empty());
    assert!(board.delivered.is_empty());
    assert!(board.cycles.is_empty());
}

#[test]
fn delivering_the_last_item_keeps_the_board_loadable() {
    // Git does not track empty directories: once the last item file is removed in the
    // delivery commit, `docs/work-items/` disappears from fresh checkouts.
    let repo = TempRepo::new("last-item");
    repo.write_item("A", "p0", 1, &[]);
    repo.commit("chore: add A");
    repo.git(&["rm", "-q", "docs/work-items/A.md"]);
    repo.git(&[
        "commit",
        "-q",
        "-m",
        "feat: deliver A",
        "-m",
        "Work-Item: A",
    ]);
    assert!(!repo.root.join("docs/work-items").exists());
    let board = repo.board();
    assert!(board.items.is_empty());
    assert_eq!(board.delivered, vec!["A".to_string()]);
    assert!(board.get("A").is_err());
}

#[test]
fn work_item_path_is_repo_relative() {
    let repo = TempRepo::new("rel-path");
    repo.write_item("A", "p0", 1, &[]);
    let board = repo.board();
    assert_eq!(board.items[0].path, Path::new("docs/work-items/A.md"));
}

#[test]
fn detects_two_cycle_and_self_loop() {
    let repo = TempRepo::new("cycles");
    repo.write_item("A", "p0", 1, &["B"]);
    repo.write_item("B", "p0", 2, &["A"]);
    repo.write_item("S", "p0", 3, &["S"]);
    repo.write_item("T", "p0", 4, &["A"]);
    repo.write_item("OK", "p0", 5, &[]);
    repo.commit("chore: seed");

    let board = repo.board();
    assert_eq!(
        board.cycles,
        vec![
            vec!["A".to_string(), "B".to_string()],
            vec!["S".to_string()]
        ]
    );
    assert_eq!(ids(&board.ready()), vec!["OK"]);
    for id in ["A", "B", "S", "T"] {
        let item = match board.get(id) {
            Ok(item) => item,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(item.state, WorkItemState::Blocked, "{id}");
    }
}

#[test]
fn get_unknown_id_is_not_found() {
    let repo = TempRepo::new("get-missing");
    repo.write_item("A", "p0", 1, &[]);
    let board = repo.board();
    assert!(matches!(
        board.get("NOPE"),
        Err(Error::WorkItemNotFound { ref id }) if id == "NOPE"
    ));
    assert!(board.get("A").is_ok());
}

#[test]
fn empty_non_repository_directory_is_a_git_error() {
    let dir = TempRepo::uninitialized("nogit");
    // Skip when the OS temp dir itself lives inside a Git repository.
    let inside_repo = dir
        .git_command()
        .args(["rev-parse", "--git-dir"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(true);
    if inside_repo {
        return;
    }
    // Even an absent backlog directory reports the missing repository first.
    assert!(fs::remove_dir_all(dir.root.join("docs")).is_ok());
    assert!(matches!(dir.load(), Err(Error::Git { .. })));
    assert!(matches!(head_exists(&dir.root), Err(Error::Git { .. })));
}

#[test]
fn corrupt_branch_tip_is_an_error_not_unborn() {
    let repo = TempRepo::new("corrupt-ref");
    repo.write_item("A", "p0", 1, &[]);
    repo.commit("feat: deliver A\n\nWork-Item: A");
    let head_ref = repo.git_out(&["symbolic-ref", "HEAD"]);
    let ref_path = repo.root.join(".git").join(head_ref);
    assert!(fs::write(&ref_path, "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef\n").is_ok());

    assert!(matches!(head_exists(&repo.root), Err(Error::Git { .. })));
    assert!(matches!(
        delivered_ids(&repo.root, "Work-Item"),
        Err(Error::Git { .. })
    ));
    assert!(matches!(repo.load(), Err(Error::Git { .. })));
}

#[test]
fn missing_commit_object_is_an_error_not_unborn() {
    let repo = TempRepo::new("missing-object");
    repo.write_item("A", "p0", 1, &[]);
    repo.commit("feat: deliver A\n\nWork-Item: A");
    let sha = repo.git_out(&["rev-parse", "HEAD"]);
    let object = repo
        .root
        .join(".git/objects")
        .join(&sha[..2])
        .join(&sha[2..]);
    // Loose objects are read-only on some platforms.
    assert!(fs::remove_file(&object).is_ok(), "{}", object.display());

    assert!(matches!(head_exists(&repo.root), Err(Error::Git { .. })));
    assert!(matches!(
        delivered_ids(&repo.root, "Work-Item"),
        Err(Error::Git { .. })
    ));
}

#[test]
fn detached_head_on_valid_commit_works() {
    let repo = TempRepo::new("detached");
    repo.write_item("A", "p0", 1, &[]);
    repo.commit("feat: deliver A\n\nWork-Item: A");
    repo.commit("chore: later");
    repo.git(&["checkout", "-q", "--detach", "HEAD~1"]);

    assert!(matches!(head_exists(&repo.root), Ok(true)));
    assert!(matches!(
        delivered_ids(&repo.root, "Work-Item"),
        Ok(set) if set.iter().map(String::as_str).eq(["A"])
    ));
}

#[test]
fn file_named_head_does_not_break_trailer_scan() {
    let repo = TempRepo::new("file-head");
    repo.write_raw_at("HEAD", "just a file");
    repo.commit("feat: deliver A\n\nWork-Item: A");
    assert!(repo.root.join("HEAD").is_file());
    assert!(matches!(
        delivered_ids(&repo.root, "Work-Item"),
        Ok(set) if set.iter().map(String::as_str).eq(["A"])
    ));
}

#[test]
fn trailer_format_injection_is_rejected_by_delivered_ids() {
    let repo = TempRepo::new("inject");
    repo.commit("feat: x\n\nWork-Item: A");
    for bad in [
        "Work-Item)%nGHOST%n",
        "",
        "-Work",
        "Work_Item",
        "Work Item",
        "Work-Item:",
        "Wörk",
    ] {
        assert!(
            matches!(
                delivered_ids(&repo.root, bad),
                Err(Error::InvalidConfig { .. })
            ),
            "trailer {bad:?} must be rejected"
        );
    }
    let config = ProjectConfig {
        trailer: "Work-Item)%nGHOST%n".to_string(),
        ..ProjectConfig::default()
    };
    assert!(matches!(
        Board::load(&repo.root, &config),
        Err(Error::InvalidConfig { .. })
    ));
}

#[test]
fn config_validation_rejects_bad_trailers_and_work_items_dirs() {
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
        let repo = TempRepo::uninitialized("cfg");
        let toml = format!("{key} = \"{value}\"\n");
        assert!(fs::write(repo.root.join(".delivery.toml"), toml).is_ok());
        assert!(
            matches!(
                ProjectConfig::load(&repo.root),
                Err(Error::InvalidConfig { .. })
            ),
            "{key}={value:?} must be rejected"
        );
    }
    let repo = TempRepo::uninitialized("cfg-ok");
    let toml = "trailer = \"Closes-Item2\"\nwork_items_dir = \"backlog/items\"\n";
    assert!(fs::write(repo.root.join(".delivery.toml"), toml).is_ok());
    assert!(ProjectConfig::load(&repo.root).is_ok());
}

#[test]
fn board_load_rejects_escaping_work_items_dir_for_direct_callers() {
    let repo = TempRepo::new("escape");
    assert!(fs::create_dir_all(repo.base.join("shared")).is_ok());
    for dir in ["../shared", "/tmp", "docs/../../shared", ""] {
        let config = ProjectConfig {
            work_items_dir: dir.to_string(),
            ..ProjectConfig::default()
        };
        match Board::load(&repo.root, &config) {
            Err(Error::InvalidConfig { path, .. }) => {
                assert_eq!(path, repo.root.join(".delivery.toml"), "{dir:?}");
            }
            other => panic!("{dir:?} must be rejected, got {other:?}"),
        }
    }
}

#[test]
fn loads_this_repositorys_own_work_items() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/work-items");
    let repo = TempRepo::new("self");
    let Ok(entries) = fs::read_dir(&source) else {
        panic!("cannot read {}", source.display());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "md")
            && let Some(name) = path.file_name()
        {
            assert!(fs::copy(&path, repo.root.join("docs/work-items").join(name)).is_ok());
        }
    }
    repo.commit("chore: seed");

    // Invariants derived from the fixture itself, so delivering a backlog item never breaks this.
    // The fresh temp repo has no delivery trailers: nothing is delivered, so any dependency is unmet.
    let board = repo.board();
    assert!(board.cycles.is_empty(), "cycles: {:?}", board.cycles);
    assert!(board.delivered.is_empty());
    for item in &board.items {
        let id = &item.meta.id;
        if item.meta.depends_on.is_empty() {
            assert_eq!(item.state, WorkItemState::Ready, "{id}");
            assert!(item.unmet_dependencies.is_empty(), "{id}");
        } else {
            let mut expected = item.meta.depends_on.clone();
            expected.sort();
            expected.dedup();
            assert_eq!(item.state, WorkItemState::Blocked, "{id}");
            assert_eq!(item.unmet_dependencies, expected, "{id}");
        }
    }
}

#[test]
fn subdirectory_of_a_repository_is_not_a_valid_root() {
    let repo = TempRepo::new("subdir");
    repo.write_item("A", "p0", 1, &[]);
    repo.commit("chore: seed");
    let sub = repo.root.join("docs");
    for result in [
        ensure_worktree_root(&sub).map(|_| ()),
        Board::load(&sub, &ProjectConfig::default()).map(|_| ()),
    ] {
        match result {
            Err(Error::Git { message, .. }) => {
                assert!(
                    message.contains("not the repository top-level"),
                    "{message}"
                );
            }
            other => panic!("expected Error::Git, got {other:?}"),
        }
    }
    let top = ensure_worktree_root(&repo.root);
    assert!(
        matches!(top, Ok(ref p) if Some(p.as_path()) == fs::canonicalize(&repo.root).ok().as_deref())
    );
}

#[test]
fn linked_worktree_is_a_valid_root() {
    let repo = TempRepo::new("linked");
    repo.write_item("A", "p0", 1, &[]);
    repo.commit("feat: deliver Z\n\nWork-Item: Z");
    let linked = repo.base.join("linked-wt");
    let Some(linked_str) = linked.to_str() else {
        panic!("non-UTF-8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "wt-branch", linked_str]);
    assert!(linked.join(".git").is_file());

    assert!(ensure_worktree_root(&linked).is_ok());
    match Board::load(&linked, &ProjectConfig::default()) {
        Ok(board) => {
            assert_eq!(ids(&board.items), vec!["A"]);
            assert_eq!(board.delivered, vec!["Z".to_string()]);
        }
        Err(err) => panic!("linked worktree failed to load: {err}"),
    }
}

#[cfg(unix)]
mod symlinks {
    use std::os::unix::fs::symlink;

    use super::*;

    fn outside_dir_with_item(repo: &TempRepo, id: &str) -> PathBuf {
        let outside = repo.base.join("outside");
        assert!(fs::create_dir_all(&outside).is_ok());
        let content = format!("+++\nid = \"{id}\"\ntitle = \"x\"\npriority = \"p0\"\n+++\n");
        assert!(fs::write(outside.join(format!("{id}.md")), content).is_ok());
        outside
    }

    #[test]
    fn work_items_dir_symlinked_outside_the_repository_is_rejected() {
        let repo = TempRepo::new("symlink-dir");
        let outside = outside_dir_with_item(&repo, "A");
        assert!(fs::remove_dir_all(repo.root.join("docs/work-items")).is_ok());
        assert!(symlink(&outside, repo.root.join("docs/work-items")).is_ok());
        match repo.load() {
            Err(Error::InvalidConfig { path, .. }) => {
                assert_eq!(path, repo.root.join(".delivery.toml"));
            }
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
    }

    #[test]
    fn dangling_work_items_dir_symlink_is_a_read_error() {
        let repo = TempRepo::new("symlink-dangling");
        assert!(fs::remove_dir_all(repo.root.join("docs/work-items")).is_ok());
        assert!(symlink(repo.root.join("nowhere"), repo.root.join("docs/work-items")).is_ok());
        assert!(matches!(repo.load(), Err(Error::ReadFile { .. })));
    }

    #[test]
    fn dangling_symlink_is_an_error_even_with_trailing_separator_or_dot() {
        let repo = TempRepo::new("symlink-dangling-norm");
        assert!(fs::remove_dir_all(repo.root.join("docs/work-items")).is_ok());
        assert!(symlink(repo.root.join("nowhere"), repo.root.join("docs/work-items")).is_ok());
        for dir in ["docs/work-items/", "docs/work-items/."] {
            let config = ProjectConfig {
                work_items_dir: dir.to_string(),
                ..ProjectConfig::default()
            };
            let result = Board::load(&repo.root, &config);
            assert!(
                matches!(result, Err(Error::ReadFile { .. })),
                "{dir}: expected ReadFile, got {result:?}"
            );
        }
    }

    #[test]
    fn dangling_parent_symlink_is_an_error() {
        let repo = TempRepo::new("symlink-dangling-parent");
        assert!(fs::remove_dir_all(repo.root.join("docs")).is_ok());
        assert!(symlink(repo.root.join("nowhere"), repo.root.join("docs")).is_ok());
        assert!(matches!(repo.load(), Err(Error::ReadFile { .. })));
    }

    #[test]
    fn missing_leaf_under_parent_symlinked_outside_is_rejected() {
        let repo = TempRepo::new("symlink-parent-outside");
        let outside = repo.base.join("outside-parent");
        assert!(fs::create_dir_all(&outside).is_ok());
        assert!(fs::remove_dir_all(repo.root.join("docs")).is_ok());
        assert!(symlink(&outside, repo.root.join("docs")).is_ok());
        assert!(matches!(repo.load(), Err(Error::InvalidConfig { .. })));
    }

    #[test]
    fn markdown_symlink_resolving_outside_the_repository_is_rejected() {
        let repo = TempRepo::new("symlink-file");
        let outside = outside_dir_with_item(&repo, "A");
        assert!(symlink(outside.join("A.md"), repo.root.join("docs/work-items/A.md")).is_ok());
        match repo.load() {
            Err(Error::InvalidWorkItem { path, .. }) => {
                assert_eq!(path, Path::new("docs/work-items/A.md"));
            }
            other => panic!("expected InvalidWorkItem, got {other:?}"),
        }
    }

    #[test]
    fn symlinks_that_stay_inside_the_repository_are_accepted() {
        let repo = TempRepo::new("symlink-inside");
        assert!(fs::create_dir_all(repo.root.join("docs/store")).is_ok());
        repo.write_raw_at(
            "docs/store/A.md",
            "+++\nid = \"A\"\ntitle = \"x\"\npriority = \"p0\"\n+++\nbody\n",
        );
        assert!(symlink("../store/A.md", repo.root.join("docs/work-items/A.md")).is_ok());
        assert_eq!(ids(&repo.board().items), vec!["A"]);

        // A directory symlink that stays inside the repository is accepted too.
        assert!(fs::remove_file(repo.root.join("docs/work-items/A.md")).is_ok());
        assert!(fs::remove_dir(repo.root.join("docs/work-items")).is_ok());
        assert!(symlink("store", repo.root.join("docs/work-items")).is_ok());
        assert_eq!(ids(&repo.board().items), vec!["A"]);
    }
}
