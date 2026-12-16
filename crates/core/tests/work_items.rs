use std::fs;
use std::path::Path;

use crate::common::{TempDir, TempRepo, git_command};
use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Error;
use kalibr_core::git::{ensure_git_repo, ensure_worktree_root, head_exists};
use kalibr_core::work_item::{
    Board, NewWorkItemInput, Priority, WorkItem, WorkItemError, WorkItemState, create_work_item,
    delivered_ids, parse_work_item,
};

fn write_work_item(repo: &TempRepo, id: &str, priority: &str, rank: u32, deps: &[&str]) {
    let deps_list = deps
        .iter()
        .map(|d| format!("\"{d}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let extra = format!("priority = \"{priority}\"\nrank = {rank}\ndepends_on = [{deps_list}]\n");
    repo.write_item(id, &extra, &format!("Body of {id}\n"));
}

fn remove_item(repo: &TempRepo, id: &str) {
    let path = repo.root().join("docs/work-items").join(format!("{id}.md"));
    assert!(fs::remove_file(&path).is_ok());
}

fn load(repo: &TempRepo) -> kalibr_core::error::Result<Board> {
    Board::load(repo.root(), &ProjectConfig::default())
}

fn board(repo: &TempRepo) -> Board {
    match load(repo) {
        Ok(board) => board,
        Err(err) => panic!("board load failed: {err}"),
    }
}

fn ids(items: &[WorkItem]) -> Vec<&str> {
    items.iter().map(|i| i.meta.id.as_str()).collect()
}

#[test]
fn unborn_head_has_no_delivered_ids() {
    let repo = TempRepo::new();
    // Phase 1: unborn HEAD with absent `work_items_dir` yields an empty board.
    assert!(ensure_git_repo(repo.root()).is_ok());
    assert!(!repo.root().join("docs/work-items").exists());
    let empty = board(&repo);
    assert!(empty.items.is_empty());
    assert!(empty.cycles.is_empty());
    assert!(empty.delivered.is_empty());

    // Phase 2: unborn HEAD with an open item loads with repo-relative path and Ready state.
    write_work_item(&repo, "A", "p0", 1, &[]);
    assert!(matches!(head_exists(repo.root()), Ok(false)));
    assert!(matches!(
        delivered_ids(repo.root(), "Work-Item"),
        Ok(set) if set.is_empty()
    ));
    let b = board(&repo);
    assert_eq!(ids(&b.items), vec!["A"]);
    assert_eq!(b.items[0].path, Path::new("docs/work-items/A.md"));
    assert_eq!(b.items[0].state, WorkItemState::Ready);
    assert!(b.delivered.is_empty());
}

#[test]
fn delivered_via_trailer_unblocks_dependents() {
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    write_work_item(&repo, "B", "p0", 2, &["A"]);
    // Check own work items with an empty initial commit (files live in the working tree).
    repo.commit_empty("chore: seed");

    let b = board(&repo);
    assert_eq!(ids(&b.ready()), vec!["A"]);
    assert_eq!(b.items[1].state, WorkItemState::Blocked);
    assert_eq!(b.items[1].unmet_dependencies, vec!["A".to_string()]);

    remove_item(&repo, "A");
    repo.commit_all("feat(core): deliver A\n\nWork-Item: A");

    let b = board(&repo);
    assert_eq!(b.delivered, vec!["A".to_string()]);
    assert_eq!(ids(&b.items), vec!["B"]);
    assert_eq!(b.items[0].state, WorkItemState::Ready);
    assert!(b.items[0].unmet_dependencies.is_empty());
    assert_eq!(ids(&b.ready()), vec!["B"]);
}

#[test]
fn delivery_on_unmerged_branch_does_not_unblock_dependency() {
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    write_work_item(&repo, "B", "p0", 2, &["A"]);
    repo.commit_all("chore: seed A and B");

    // Deliver A only on an unmerged side branch.
    repo.git(&["checkout", "-q", "-b", "side"]);
    remove_item(&repo, "A");
    repo.commit_all("feat(core): deliver A\n\nWork-Item: A");

    // Back on main: the trailer on `side` is unreachable from HEAD, so B stays blocked.
    repo.git(&["checkout", "-q", "main"]);
    assert!(matches!(
        delivered_ids(repo.root(), "Work-Item"),
        Ok(set) if set.is_empty()
    ));
    let before_merge = board(&repo);
    assert!(before_merge.delivered.is_empty());
    assert_eq!(ids(&before_merge.ready()), vec!["A"]);
    let Ok(b_before) = before_merge.get("B") else {
        panic!("expected B on board before merge");
    };
    assert_eq!(b_before.state, WorkItemState::Blocked);
    assert_eq!(b_before.unmet_dependencies, vec!["A".to_string()]);

    // Merging `side` makes the trailer reachable from HEAD and unblocks B.
    repo.git(&["merge", "-q", "--no-ff", "side", "-m", "merge side"]);
    let after_merge = board(&repo);
    assert_eq!(after_merge.delivered, vec!["A".to_string()]);
    assert_eq!(ids(&after_merge.items), vec!["B"]);
    assert_eq!(after_merge.items[0].state, WorkItemState::Ready);
    assert!(after_merge.items[0].unmet_dependencies.is_empty());
    assert_eq!(ids(&after_merge.ready()), vec!["B"]);
}

#[test]
fn non_directory_ancestor_of_work_items_dir_is_a_read_error() {
    let repo = TempRepo::new();
    repo.write("docs", "not a directory\n");
    assert!(matches!(load(&repo), Err(Error::ReadFile { .. })));
}

#[test]
fn trailer_key_is_matched_case_insensitively_and_custom_trailer_is_honoured() {
    let repo = TempRepo::new();
    repo.commit_empty("feat: one\n\nwork-item: LOWER");
    repo.commit_empty("feat: two\n\nShip-It: CUSTOM");
    let (work_item, custom) = std::thread::scope(|s| {
        let a = s.spawn(|| delivered_ids(repo.root(), "Work-Item"));
        let b = s.spawn(|| delivered_ids(repo.root(), "Ship-It"));
        let Ok(a) = a.join() else {
            panic!("Work-Item worker panicked");
        };
        let Ok(b) = b.join() else {
            panic!("Ship-It worker panicked");
        };
        (a, b)
    });
    assert!(matches!(&work_item, Ok(set) if set.iter().map(String::as_str).eq(["LOWER"])));
    assert!(matches!(&custom, Ok(set) if set.iter().map(String::as_str).eq(["CUSTOM"])));
}

#[test]
fn trailer_text_in_body_paragraph_is_not_counted() {
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    write_work_item(&repo, "B", "p0", 2, &["A"]);
    repo.commit_empty(
        "docs: mention\n\nWork-Item: A\nthis paragraph is not a trailer block because of this line.\n\nTrailing text.",
    );
    repo.commit_empty("docs: prose\n\nSee the convention `Work-Item: A` described above.");

    let b = board(&repo);
    assert!(b.delivered.is_empty(), "delivered: {:?}", b.delivered);
    assert_eq!(ids(&b.ready()), vec!["A"]);
}

#[test]
fn reopened_item_with_old_trailer_stays_open_and_blocks_dependents() {
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    repo.commit_all("feat: deliver A\n\nWork-Item: A");
    write_work_item(&repo, "B", "p0", 2, &["A"]);
    repo.commit_all("chore: reopen A and add B");

    let b = board(&repo);
    assert_eq!(b.delivered, vec!["A".to_string()]);
    assert_eq!(ids(&b.items), vec!["A", "B"]);
    assert_eq!(b.items[0].state, WorkItemState::Ready);
    assert_eq!(b.items[1].state, WorkItemState::Blocked);
    assert_eq!(b.items[1].unmet_dependencies, vec!["A".to_string()]);
}

#[test]
fn duplicate_ids_are_rejected_with_both_paths() {
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    repo.write(
        "docs/work-items/COPY.md",
        "+++\nid = \"A\"\ntitle = \"x\"\npriority = \"p0\"\n+++\n",
    );
    match load(&repo) {
        Err(Error::WorkItem(WorkItemError::Duplicate { id, first, second })) => {
            assert_eq!(id, "A");
            assert_eq!(first, Path::new("docs/work-items/A.md"));
            assert_eq!(second, Path::new("docs/work-items/COPY.md"));
        }
        other => panic!("expected DuplicateWorkItem, got {other:?}"),
    }
}

#[test]
fn stem_mismatch_is_rejected() {
    let repo = TempRepo::new();
    repo.write(
        "docs/work-items/WRONG.md",
        "+++\nid = \"RIGHT\"\ntitle = \"x\"\npriority = \"p0\"\n+++\n",
    );
    assert!(matches!(
        load(&repo),
        Err(Error::WorkItem(WorkItemError::Invalid { .. }))
    ));
}

#[test]
fn non_markdown_files_and_directories_are_ignored() {
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    repo.write("docs/work-items/notes.txt", "ignore me");
    repo.write("docs/work-items/README", "ignore me");
    assert!(fs::create_dir_all(repo.root().join("docs/work-items/nested.md")).is_ok());
    repo.write("docs/work-items/sub/B.md", "not a work item");
    assert_eq!(ids(&board(&repo).items), vec!["A"]);
}

#[test]
fn delivering_the_last_item_keeps_the_board_loadable() {
    // Git does not track empty directories: once the last item file is removed in the
    // delivery commit, `docs/work-items/` disappears from fresh checkouts.
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    repo.commit_all("chore: add A");
    repo.git(&["rm", "-q", "docs/work-items/A.md"]);
    repo.git(&[
        "commit",
        "-q",
        "-m",
        "feat: deliver A",
        "-m",
        "Work-Item: A",
    ]);
    assert!(!repo.root().join("docs/work-items").exists());
    let b = board(&repo);
    assert!(b.items.is_empty());
    assert!(b.cycles.is_empty());
    assert_eq!(b.delivered, vec!["A".to_string()]);
    assert!(b.get("A").is_err());
}

#[test]
fn empty_non_repository_directory_is_a_git_error() {
    let dir = TempDir::new("work-items-nogit");
    // Skip when the OS temp dir itself lives inside a Git repository.
    let inside_repo = git_command()
        .arg("-C")
        .arg(dir.path())
        .args(["rev-parse", "--git-dir"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(true);
    if inside_repo {
        return;
    }
    // Even an absent backlog directory reports the missing repository first.
    assert!(matches!(
        ensure_git_repo(dir.path()),
        Err(Error::Git { .. })
    ));
    assert!(matches!(
        Board::load(dir.path(), &ProjectConfig::default()),
        Err(Error::Git { .. })
    ));
    assert!(matches!(head_exists(dir.path()), Err(Error::Git { .. })));
}

#[test]
fn corrupt_branch_tip_is_an_error_not_unborn() {
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    repo.commit_all("feat: deliver A\n\nWork-Item: A");
    let head_ref = repo.git(&["symbolic-ref", "HEAD"]);
    let ref_path = repo.root().join(".git").join(head_ref);
    assert!(fs::write(&ref_path, "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef\n").is_ok());

    let (h, d, l) = std::thread::scope(|s| {
        let h = s.spawn(|| head_exists(repo.root()));
        let d = s.spawn(|| delivered_ids(repo.root(), "Work-Item"));
        let l = s.spawn(|| load(&repo));
        let Ok(h) = h.join() else {
            panic!("head_exists worker panicked");
        };
        let Ok(d) = d.join() else {
            panic!("delivered_ids worker panicked");
        };
        let Ok(l) = l.join() else {
            panic!("load worker panicked");
        };
        (h, d, l)
    });
    assert!(matches!(h, Err(Error::Git { .. })));
    assert!(matches!(d, Err(Error::Git { .. })));
    assert!(matches!(l, Err(Error::Git { .. })));
}

#[test]
fn missing_commit_object_is_an_error_not_unborn() {
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    let sha = repo.commit_all("feat: deliver A\n\nWork-Item: A");
    let object = repo
        .root()
        .join(".git/objects")
        .join(&sha[..2])
        .join(&sha[2..]);
    // Loose objects are read-only on some platforms.
    assert!(fs::remove_file(&object).is_ok(), "{}", object.display());

    let (h, d) = std::thread::scope(|s| {
        let h = s.spawn(|| head_exists(repo.root()));
        let d = s.spawn(|| delivered_ids(repo.root(), "Work-Item"));
        let Ok(h) = h.join() else {
            panic!("head_exists worker panicked");
        };
        let Ok(d) = d.join() else {
            panic!("delivered_ids worker panicked");
        };
        (h, d)
    });
    assert!(matches!(h, Err(Error::Git { .. })));
    assert!(matches!(d, Err(Error::Git { .. })));
}

#[test]
fn detached_head_on_valid_commit_works() {
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    repo.commit_empty("feat: deliver A\n\nWork-Item: A");
    repo.commit_empty("chore: later");
    repo.git(&["checkout", "-q", "--detach", "HEAD~1"]);

    assert!(matches!(head_exists(repo.root()), Ok(true)));
    assert!(matches!(
        delivered_ids(repo.root(), "Work-Item"),
        Ok(set) if set.iter().map(String::as_str).eq(["A"])
    ));
}

#[test]
fn file_named_head_does_not_break_trailer_scan() {
    let repo = TempRepo::new();
    repo.write("HEAD", "just a file");
    repo.commit_all("feat: deliver A\n\nWork-Item: A");
    assert!(repo.root().join("HEAD").is_file());
    assert!(matches!(
        delivered_ids(repo.root(), "Work-Item"),
        Ok(set) if set.iter().map(String::as_str).eq(["A"])
    ));
}

#[test]
fn trailer_format_injection_is_rejected_by_delivered_ids() {
    let repo = TempRepo::new();
    repo.commit_empty("feat: x\n\nWork-Item: A");
    let bad = "Work-Item)%nGHOST%n";
    assert!(
        matches!(
            delivered_ids(repo.root(), bad),
            Err(Error::InvalidConfig { .. })
        ),
        "trailer {bad:?} must be rejected"
    );
    let config = ProjectConfig {
        trailer: bad.to_string(),
        ..ProjectConfig::default()
    };
    assert!(matches!(
        Board::load(repo.root(), &config),
        Err(Error::InvalidConfig { .. })
    ));
}

#[test]
fn board_load_rejects_escaping_work_items_dir_for_direct_callers() {
    let base = TempDir::new("work-items-escape");
    let root = base.path().join("repo");
    assert!(fs::create_dir(&root).is_ok());
    assert!(fs::create_dir(base.path().join("shared")).is_ok());
    for dir in ["../shared", "/tmp", "docs/../../shared", ""] {
        let config = ProjectConfig {
            work_items_dir: dir.to_string(),
            ..ProjectConfig::default()
        };
        match Board::load(&root, &config) {
            Err(Error::InvalidConfig { path, .. }) => {
                assert_eq!(path, root.join(".delivery.toml"), "{dir:?}");
            }
            other => panic!("{dir:?} must be rejected, got {other:?}"),
        }
    }
}

#[test]
fn loads_this_repositorys_own_work_items() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/work-items");
    let repo = TempRepo::new();
    let dest = repo.root().join("docs/work-items");
    assert!(fs::create_dir_all(&dest).is_ok());
    let Ok(entries) = fs::read_dir(&source) else {
        panic!("cannot read {}", source.display());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "md")
            && let Some(name) = path.file_name()
        {
            assert!(fs::copy(&path, dest.join(name)).is_ok());
        }
    }
    // Check own work items with an empty initial commit (files live in the working tree).
    repo.commit_empty("chore: seed");

    // Invariants derived from the fixture itself, so delivering a backlog item never breaks this.
    // The fresh temp repo has no delivery trailers: nothing is delivered, so any dependency is unmet.
    let b = board(&repo);
    assert!(b.cycles.is_empty(), "cycles: {:?}", b.cycles);
    assert!(b.delivered.is_empty());
    for item in &b.items {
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
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    // Check own work items with an empty initial commit (files live in the working tree).
    repo.commit_empty("chore: seed");
    let sub = repo.root().join("docs");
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
    let top = ensure_worktree_root(repo.root());
    assert!(
        matches!(top, Ok(ref p) if Some(p.as_path()) == fs::canonicalize(repo.root()).ok().as_deref())
    );
}

#[test]
fn linked_worktree_is_a_valid_root() {
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    repo.commit_all("feat: deliver Z\n\nWork-Item: Z");
    let linked = repo.base().join("linked-wt");
    let Some(linked_str) = linked.to_str() else {
        panic!("non-UTF-8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "wt-branch", linked_str]);
    assert!(linked.join(".git").is_file());

    assert!(ensure_worktree_root(&linked).is_ok());
    match Board::load(&linked, &ProjectConfig::default()) {
        Ok(b) => {
            assert_eq!(ids(&b.items), vec!["A"]);
            assert_eq!(b.delivered, vec!["Z".to_string()]);
        }
        Err(err) => panic!("linked worktree failed to load: {err}"),
    }
}

#[test]
fn create_work_item_scaffolds_round_trips_and_validates_inputs() {
    let repo = TempRepo::new();
    repo.write_config("");
    repo.commit_empty("feat: deliver BASE-0\n\nWork-Item: BASE-0");

    let created = create_work_item(
        repo.root(),
        NewWorkItemInput {
            id: "FEAT-1".to_string(),
            title: "Handle \"quotes\" & +++ delimiters".to_string(),
            priority: Priority::P1,
            on_hold: None,
            rank: 20,
            lane: "core".to_string(),
            depends_on: vec!["BASE-0".to_string()],
        },
    );
    let item = match created {
        Ok(item) => item,
        Err(err) => panic!("expected create_work_item to succeed: {err}"),
    };
    assert_eq!(item.state, WorkItemState::Ready);
    assert_eq!(item.path, Path::new("docs/work-items/FEAT-1.md"));

    let raw = fs::read_to_string(repo.root().join("docs/work-items/FEAT-1.md")).unwrap_or_default();
    let (parsed_meta, parsed_body) = match parse_work_item(&item.path, &raw) {
        Ok(res) => res,
        Err(err) => panic!("expected created file to parse: {err}"),
    };
    assert_eq!(parsed_meta, item.meta);
    assert_eq!(parsed_body, item.body);

    // Existing file is refused with AlreadyExists.
    let dup = create_work_item(
        repo.root(),
        NewWorkItemInput {
            id: "FEAT-1".to_string(),
            title: "Duplicate".to_string(),
            priority: Priority::P1,
            on_hold: None,
            rank: 0,
            lane: "feature".to_string(),
            depends_on: Vec::new(),
        },
    );
    assert!(matches!(
        dup,
        Err(Error::WorkItem(WorkItemError::AlreadyExists { ref id, .. })) if id == "FEAT-1"
    ));

    // Invalid IDs (including drive-relative & Windows device names) and invalid depends_on / titles.
    for bad_id in [
        "", "  ", ".", "..", "a/b", "a\\b", "a\nb", "C:FEAT", "CON", "con.md", "NUL", "FEAT.",
        "FEAT ",
    ] {
        let res = create_work_item(
            repo.root(),
            NewWorkItemInput {
                id: bad_id.to_string(),
                title: "Valid title".to_string(),
                priority: Priority::P1,
                on_hold: None,
                rank: 0,
                lane: "feature".to_string(),
                depends_on: Vec::new(),
            },
        );
        assert!(
            matches!(res, Err(Error::WorkItem(WorkItemError::Invalid { .. }))),
            "bad id {bad_id:?} must fail, got {res:?}"
        );
    }
    let bad_dep = create_work_item(
        repo.root(),
        NewWorkItemInput {
            id: "FEAT-DEP".to_string(),
            title: "Valid title".to_string(),
            priority: Priority::P1,
            on_hold: None,
            rank: 0,
            lane: "feature".to_string(),
            depends_on: vec!["C:BAD".to_string()],
        },
    );
    assert!(
        matches!(bad_dep, Err(Error::WorkItem(WorkItemError::Invalid { .. }))),
        "bad depends_on must fail, got {bad_dep:?}"
    );
    assert!(!repo.root().join("docs/work-items/FEAT-DEP.md").exists());

    for bad_title in ["", "   ", "line1\nline2", "line1\r\nline2"] {
        let res = create_work_item(
            repo.root(),
            NewWorkItemInput {
                id: "FEAT-BAD".to_string(),
                title: bad_title.to_string(),
                priority: Priority::P1,
                on_hold: None,
                rank: 0,
                lane: "feature".to_string(),
                depends_on: Vec::new(),
            },
        );
        assert!(
            matches!(res, Err(Error::WorkItem(WorkItemError::Invalid { .. }))),
            "bad title {bad_title:?} must fail, got {res:?}"
        );
    }

    // If Board::load fails after the new file was created, the new file is removed.
    repo.write("docs/work-items/BROKEN.md", "not valid frontmatter\n");
    let post_fail = create_work_item(
        repo.root(),
        NewWorkItemInput {
            id: "FEAT-CLEAN".to_string(),
            title: "Should be cleaned up".to_string(),
            priority: Priority::P1,
            on_hold: None,
            rank: 0,
            lane: "feature".to_string(),
            depends_on: Vec::new(),
        },
    );
    assert!(
        matches!(
            post_fail,
            Err(Error::WorkItem(WorkItemError::Invalid { .. }))
        ),
        "expected broken backlog to fail post-create load, got {post_fail:?}"
    );
    assert!(
        !repo.root().join("docs/work-items/FEAT-CLEAN.md").exists(),
        "newly created file must be removed when post-create Board::load fails"
    );
}

#[test]
fn create_work_item_writes_the_on_hold_reason_and_refuses_a_bad_one() {
    let repo = TempRepo::new();
    repo.write_config("");
    let input = |id: &str, on_hold: Option<&str>| NewWorkItemInput {
        id: id.to_string(),
        title: "Held".to_string(),
        priority: Priority::P0,
        on_hold: on_hold.map(str::to_string),
        rank: 0,
        lane: "feature".to_string(),
        depends_on: Vec::new(),
    };

    let held = match create_work_item(repo.root(), input("HELD-1", Some("owner decision: GO?"))) {
        Ok(item) => item,
        Err(err) => panic!("expected a held item to be created: {err}"),
    };
    assert_eq!(held.meta.priority, Priority::P0);
    assert_eq!(held.meta.on_hold.as_deref(), Some("owner decision: GO?"));
    let raw = fs::read_to_string(repo.root().join("docs/work-items/HELD-1.md")).unwrap_or_default();
    let (parsed, _) = match parse_work_item(&held.path, &raw) {
        Ok(res) => res,
        Err(err) => panic!("expected the created file to parse: {err}"),
    };
    assert_eq!(parsed.on_hold, held.meta.on_hold);
    let b = board(&repo);
    assert!(b.ready().is_empty(), "a held p0 is not ready work");
    assert_eq!(
        ids(&b.held_items().cloned().collect::<Vec<_>>()),
        ["HELD-1"]
    );

    let plain = match create_work_item(repo.root(), input("PLAIN-1", None)) {
        Ok(item) => item,
        Err(err) => panic!("expected a plain item to be created: {err}"),
    };
    assert_eq!(plain.meta.on_hold, None);

    for bad in ["", "  ", "one\ntwo", "tab\there"] {
        let res = create_work_item(repo.root(), input("BAD-1", Some(bad)));
        assert!(
            matches!(
                res,
                Err(Error::WorkItem(WorkItemError::Invalid { ref message, .. }))
                    if message.contains("`on_hold`")
            ),
            "{bad:?}: {res:?}"
        );
        assert!(!repo.root().join("docs/work-items/BAD-1.md").exists());
    }
}

#[test]
fn init_in_queries_git_origin_head_and_detects_manifest_gate() {
    let repo = TempRepo::new();
    repo.commit_empty("chore: root");
    repo.git(&["checkout", "-q", "-b", "develop"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["update-ref", "refs/remotes/origin/develop", &head]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/develop",
    ]);
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );

    let report = match ProjectConfig::init_in(repo.root(), false) {
        Ok(report) => report,
        Err(err) => panic!("init_in failed: {err}"),
    };
    assert_eq!(report.base_branch, "develop");
    assert_eq!(report.gate.as_deref(), Some("cargo test"));

    let cfg = ProjectConfig::load(repo.root());
    assert!(cfg.is_ok(), "load failed: {cfg:?}");
    if let Ok(cfg) = cfg {
        assert_eq!(cfg.base_branch, "develop");
        assert_eq!(
            cfg.gate.as_ref().map(|g| g.command.as_str()),
            Some("cargo test")
        );
    }
}

#[cfg(unix)]
mod symlinks {
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    use super::*;

    fn outside_dir_with_item(repo: &TempRepo, id: &str) -> PathBuf {
        let outside = repo.base().join("outside");
        assert!(fs::create_dir_all(&outside).is_ok());
        let content = format!("+++\nid = \"{id}\"\ntitle = \"x\"\npriority = \"p0\"\n+++\n");
        assert!(fs::write(outside.join(format!("{id}.md")), content).is_ok());
        outside
    }

    #[test]
    fn work_items_dir_symlinked_outside_the_repository_is_rejected() {
        let repo = TempRepo::new();
        let outside = outside_dir_with_item(&repo, "A");
        assert!(fs::create_dir_all(repo.root().join("docs")).is_ok());
        assert!(symlink(&outside, repo.root().join("docs/work-items")).is_ok());
        match load(&repo) {
            Err(Error::InvalidConfig { path, .. }) => {
                assert_eq!(path, repo.root().join(".delivery.toml"));
            }
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
    }

    #[test]
    fn dangling_symlink_is_an_error_even_with_trailing_separator_or_dot() {
        let repo = TempRepo::new();
        assert!(fs::create_dir_all(repo.root().join("docs")).is_ok());
        assert!(
            symlink(
                repo.root().join("nowhere"),
                repo.root().join("docs/work-items")
            )
            .is_ok()
        );
        std::thread::scope(|s| {
            let handles: Vec<_> = ["docs/work-items", "docs/work-items/", "docs/work-items/."]
                .into_iter()
                .map(|dir| {
                    let root = repo.root();
                    s.spawn(move || {
                        let config = ProjectConfig {
                            work_items_dir: dir.to_string(),
                            ..ProjectConfig::default()
                        };
                        let result = Board::load(root, &config);
                        assert!(
                            matches!(result, Err(Error::ReadFile { .. })),
                            "{dir}: expected ReadFile, got {result:?}"
                        );
                    })
                })
                .collect();
            for h in handles {
                assert!(h.join().is_ok());
            }
        });
    }

    #[test]
    fn dangling_parent_symlink_is_an_error() {
        let repo = TempRepo::new();
        assert!(symlink(repo.root().join("nowhere"), repo.root().join("docs")).is_ok());
        assert!(matches!(load(&repo), Err(Error::ReadFile { .. })));
    }

    #[test]
    fn missing_leaf_under_parent_symlinked_outside_is_rejected() {
        let repo = TempRepo::new();
        let outside = repo.base().join("outside-parent");
        assert!(fs::create_dir_all(&outside).is_ok());
        assert!(symlink(&outside, repo.root().join("docs")).is_ok());
        assert!(matches!(load(&repo), Err(Error::InvalidConfig { .. })));
    }

    #[test]
    fn markdown_symlink_resolving_outside_the_repository_is_rejected() {
        let repo = TempRepo::new();
        let outside = outside_dir_with_item(&repo, "A");
        assert!(fs::create_dir_all(repo.root().join("docs/work-items")).is_ok());
        assert!(
            symlink(
                outside.join("A.md"),
                repo.root().join("docs/work-items/A.md")
            )
            .is_ok()
        );
        match load(&repo) {
            Err(Error::WorkItem(WorkItemError::Invalid { path, .. })) => {
                assert_eq!(path, Path::new("docs/work-items/A.md"));
            }
            other => panic!("expected InvalidWorkItem, got {other:?}"),
        }
    }

    #[test]
    fn symlinks_that_stay_inside_the_repository_are_accepted() {
        let repo = TempRepo::new();
        repo.write(
            "docs/store/A.md",
            "+++\nid = \"A\"\ntitle = \"x\"\npriority = \"p0\"\n+++\nbody\n",
        );
        assert!(fs::create_dir_all(repo.root().join("docs/work-items")).is_ok());
        assert!(symlink("../store/A.md", repo.root().join("docs/work-items/A.md")).is_ok());
        assert_eq!(ids(&board(&repo).items), vec!["A"]);

        // A directory symlink that stays inside the repository is accepted too.
        assert!(fs::remove_file(repo.root().join("docs/work-items/A.md")).is_ok());
        assert!(fs::remove_dir(repo.root().join("docs/work-items")).is_ok());
        assert!(symlink("store", repo.root().join("docs/work-items")).is_ok());
        assert_eq!(ids(&board(&repo).items), vec!["A"]);
    }

    #[test]
    fn create_work_item_refuses_escaping_ancestors_and_symlinked_destination() {
        let repo = TempRepo::new();
        repo.write_config("");
        repo.commit_empty("chore: init");

        // Escaping `docs` ancestor symlink is refused before writing outside the repo.
        let outside_docs = repo.base().join("outside-docs");
        assert!(fs::create_dir_all(&outside_docs).is_ok());
        assert!(symlink(&outside_docs, repo.root().join("docs")).is_ok());
        let res = create_work_item(
            repo.root(),
            NewWorkItemInput {
                id: "FEAT-ESC".to_string(),
                title: "Escape".to_string(),
                priority: Priority::P1,
                on_hold: None,
                rank: 0,
                lane: "feature".to_string(),
                depends_on: Vec::new(),
            },
        );
        assert!(
            matches!(res, Err(Error::InvalidConfig { .. })),
            "expected InvalidConfig for escaping ancestor, got {res:?}"
        );
        assert!(!outside_docs.join("work-items").exists());

        // Symlinked destination file `<work_items_dir>/<ID>.md` is refused.
        assert!(fs::remove_file(repo.root().join("docs")).is_ok());
        assert!(fs::create_dir_all(repo.root().join("docs/work-items")).is_ok());
        let outside_item = repo.base().join("outside-item.md");
        assert!(fs::write(&outside_item, "keep me\n").is_ok());
        let item_link = repo.root().join("docs/work-items/FEAT-SYM.md");
        assert!(symlink(&outside_item, &item_link).is_ok());
        let res = create_work_item(
            repo.root(),
            NewWorkItemInput {
                id: "FEAT-SYM".to_string(),
                title: "Symlink".to_string(),
                priority: Priority::P1,
                on_hold: None,
                rank: 0,
                lane: "feature".to_string(),
                depends_on: Vec::new(),
            },
        );
        assert!(
            matches!(res, Err(Error::InvalidConfig { ref path, .. }) if path == &item_link),
            "expected InvalidConfig for symlinked work item destination, got {res:?}"
        );
        assert_eq!(
            fs::read_to_string(&outside_item).ok().as_deref(),
            Some("keep me\n")
        );
    }
}

#[test]
fn show_of_a_delivered_item_names_its_most_recent_delivering_commit() {
    let repo = TempRepo::new();
    write_work_item(&repo, "A", "p0", 1, &[]);
    repo.commit_empty("feat: deliver A\n\nWork-Item: A");
    let first = repo.git(&["rev-parse", "HEAD"]);
    repo.commit_empty("chore: unrelated");
    repo.commit_empty("fix: deliver A again\n\nWork-Item: A");
    let latest = repo.git(&["rev-parse", "HEAD"]);

    assert!(fs::remove_file(repo.root().join("docs/work-items/A.md")).is_ok());
    let board = board(&repo);
    assert_ne!(first, latest);
    assert_eq!(
        board.delivered_commits.get("A").map(String::as_str),
        Some(latest.as_str())
    );
    let message = match board.get("A") {
        Err(err @ Error::WorkItem(WorkItemError::Delivered { .. })) => err.to_string(),
        other => panic!("expected Delivered, got {other:?}"),
    };
    assert!(message.contains(&latest), "{message}");
    assert!(matches!(
        board.get("NOPE"),
        Err(Error::WorkItem(WorkItemError::NotFound { .. }))
    ),);
}

/// `A` has a fiche committed, then a delivery commit removing it. Returns the delivery oid.
fn deliver_a_with_fiche(repo: &TempRepo) -> String {
    write_work_item(repo, "A", "p1", 7, &["DEP"]);
    repo.commit_all("chore: add A");
    remove_item(repo, "A");
    repo.commit_all("feat(core): deliver A\n\nWork-Item: A")
}

fn show(repo: &TempRepo, id: &str) -> kalibr_core::error::Result<WorkItem> {
    let config = ProjectConfig::default();
    Board::load(repo.root(), &config)?.show(repo.root(), &config, id)
}

#[test]
fn show_of_a_delivered_item_returns_the_fiche_from_the_delivery_parent() {
    let repo = TempRepo::new();
    let oid = deliver_a_with_fiche(&repo);
    // Later commits and an unrelated open item must not influence the historical read.
    write_work_item(&repo, "B", "p0", 1, &[]);
    repo.commit_all("chore: add B");

    let item = match show(&repo, "A") {
        Ok(item) => item,
        Err(err) => panic!("show A failed: {err}"),
    };
    assert_eq!(item.meta.id, "A");
    assert_eq!(item.meta.priority, Priority::P1);
    assert_eq!(item.meta.rank, 7);
    assert_eq!(item.meta.depends_on, vec!["DEP".to_string()]);
    assert!(item.body.contains("Body of A"), "{}", item.body);
    assert_eq!(item.path, Path::new("docs/work-items/A.md"));
    assert_eq!(item.state, WorkItemState::Delivered);
    assert!(item.unmet_dependencies.is_empty());
    assert_eq!(item.delivered_commit.as_deref(), Some(oid.as_str()));
}

#[test]
fn show_of_a_reopened_item_returns_the_open_item() {
    let repo = TempRepo::new();
    deliver_a_with_fiche(&repo);
    write_work_item(&repo, "A", "p2", 9, &[]);
    repo.commit_all("chore: reopen A");

    let item = match show(&repo, "A") {
        Ok(item) => item,
        Err(err) => panic!("show A failed: {err}"),
    };
    assert_eq!(item.meta.priority, Priority::P2);
    assert_eq!(item.state, WorkItemState::Ready);
    assert_eq!(item.delivered_commit, None);
}

#[test]
fn show_of_an_unknown_id_is_not_found() {
    let repo = TempRepo::new();
    deliver_a_with_fiche(&repo);
    assert!(matches!(
        show(&repo, "NOPE"),
        Err(Error::WorkItem(WorkItemError::NotFound { ref id })) if id == "NOPE"
    ));
}

#[test]
fn p3_without_hold_is_offered_after_every_p2_once_its_dependencies_are_delivered() {
    let repo = TempRepo::new();
    write_work_item(&repo, "LOW", "p3", 0, &[]);
    write_work_item(&repo, "MID", "p2", 9, &[]);
    write_work_item(&repo, "TOP", "p0", 5, &[]);
    // Offered once its dependency is delivered (trailer on a commit), still after every p2.
    write_work_item(&repo, "DEP3", "p3", 1, &["DONE"]);
    repo.write_item(
        "HELD3",
        "priority = \"p3\"\non_hold = \"owner decision\"\n",
        "Body\n",
    );
    repo.commit_empty("feat: deliver DONE\n\nWork-Item: DONE");

    let board = board(&repo);
    assert_eq!(ids(&board.ready()), vec!["TOP", "MID", "LOW", "DEP3"]);
}

#[test]
fn open_item_with_priority_later_is_refused_with_the_p3_and_on_hold_hint() {
    let repo = TempRepo::new();
    write_work_item(&repo, "OLD", "later", 1, &[]);

    let err = match load(&repo) {
        Err(err @ Error::WorkItem(_)) => err.to_string(),
        other => panic!("expected a work item error, got {other:?}"),
    };
    assert!(
        err.contains("`later` was removed in 0.3.0: use `p3`, and `on_hold = \"<reason>\"`"),
        "{err}"
    );
    assert!(err.contains("OLD.md"), "{err}");
}

#[test]
fn show_of_a_delivered_item_with_a_removed_priority_reads_it_as_p3_held() {
    for removed in ["later", "waiting"] {
        let repo = TempRepo::new();
        write_work_item(&repo, "A", removed, 3, &[]);
        repo.commit_all("chore: add A");
        remove_item(&repo, "A");
        repo.commit_all("feat: deliver A\n\nWork-Item: A");

        let item = match show(&repo, "A") {
            Ok(item) => item,
            Err(err) => panic!("show A ({removed}) failed: {err}"),
        };
        assert_eq!(item.meta.priority, Priority::P3, "{removed}");
        assert_eq!(
            item.meta.on_hold,
            Some(format!("historical priority {removed}")),
            "{removed}"
        );
        assert_eq!(item.state, WorkItemState::Delivered, "{removed}");
        assert_eq!(item.meta.rank, 3, "{removed}");
    }
}

#[test]
fn show_of_a_delivered_item_with_a_removed_priority_keeps_its_own_hold() {
    let repo = TempRepo::new();
    repo.write_item(
        "A",
        "priority = \"later\"\non_hold = \"owner decision\"\n",
        "Body\n",
    );
    repo.commit_all("chore: add A");
    remove_item(&repo, "A");
    repo.commit_all("feat: deliver A\n\nWork-Item: A");

    let item = match show(&repo, "A") {
        Ok(item) => item,
        Err(err) => panic!("show A failed: {err}"),
    };
    assert_eq!(item.meta.priority, Priority::P3);
    assert_eq!(item.meta.on_hold.as_deref(), Some("owner decision"));
}

#[test]
fn show_of_a_delivery_without_a_recoverable_fiche_names_the_commit() {
    // Root delivering commit: no parent.
    let root = TempRepo::new();
    let root_oid = root.commit_empty("feat: deliver A\n\nWork-Item: A");
    // Parent never had the fiche.
    let missing = TempRepo::new();
    missing.commit_empty("chore: seed");
    let missing_oid = missing.commit_empty("feat: deliver A\n\nWork-Item: A");

    for (repo, oid) in [(&root, root_oid), (&missing, missing_oid)] {
        match show(repo, "A") {
            Err(Error::WorkItem(WorkItemError::Delivered { id, commit })) => {
                assert_eq!(id, "A");
                assert_eq!(commit.as_deref(), Some(oid.as_str()));
            }
            other => panic!("expected Delivered naming {oid}, got {other:?}"),
        }
    }
}

#[test]
fn show_of_a_delivery_with_an_unparsable_historical_fiche_names_the_commit() {
    let repo = TempRepo::new();
    repo.write("docs/work-items/A.md", "not a work item\n");
    repo.commit_all("chore: add broken A");
    remove_item(&repo, "A");
    let oid = repo.commit_all("feat: deliver A\n\nWork-Item: A");

    match show(&repo, "A") {
        Err(err @ Error::WorkItem(WorkItemError::Invalid { .. })) => {
            let message = err.to_string();
            assert!(
                message.contains(&oid) && message.contains("missing frontmatter"),
                "{message}"
            );
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn board_get_still_rejects_a_delivered_item() {
    let repo = TempRepo::new();
    let oid = deliver_a_with_fiche(&repo);
    match board(&repo).get("A") {
        Err(Error::WorkItem(WorkItemError::Delivered { id, commit })) => {
            assert_eq!(id, "A");
            assert_eq!(commit.as_deref(), Some(oid.as_str()));
        }
        other => panic!("expected Delivered, got {other:?}"),
    }
}

#[test]
fn a_record_separator_in_a_trailer_value_cannot_hijack_the_delivering_commit() {
    let repo = TempRepo::new();
    repo.commit_empty("chore: seed");
    let decoy = repo.git(&["rev-parse", "HEAD"]);
    // The first trailer value mimics a commit boundary line followed by a decoy oid.
    let oid = repo.commit_empty(&format!(
        "feat: deliver B\n\nWork-Item: \u{1e}{decoy}\nWork-Item: B"
    ));
    assert_ne!(oid, decoy);

    let b = board(&repo);
    assert_eq!(b.delivered_commits.get("B"), Some(&oid));
}
