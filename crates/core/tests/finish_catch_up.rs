//! Real-Git scenarios for `[finish] behind_base = "catch_up"`: the per-repository finish lock
//! and the fast-forward of an uncommitted lot to a base that moved over paths the lot does not
//! touch. `main` lives in the repository root, the lot in a linked worktree at the commit
//! `main` had. The helpers (config, worktrees, `state`, `assert_failed`, receipts) are the ones
//! of `finish.rs`; the config values and the reason names are unit tests of the core.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kalibr_core::finish::{CatchUpReport, FailureReason as R, FinishReport, FinishStep};
use kalibr_core::review::ReviewStatus;
use kalibr_core::work_item::delivered_ids;

use crate::common::{TempDir, TempRepo};
use crate::finish::{
    ID, ITEM, MESSAGE, add_lot, approve_in, assert_failed, assert_refused_unchanged_in, base_repo,
    config_toml, load_config, lot_repo, run_in, run_with, state, submodule_repo_with,
};

const REVIEWED: &str = "\"crates/core/**\"";

/// `config_toml` with `[finish] behind_base = "catch_up"`: in the file, so the config is the one
/// `finish` loads and the base's own edits of it are real.
fn toml(gate: &str, required_on: &str) -> String {
    format!(
        "{}\n[finish]\nbehind_base = \"catch_up\"\n",
        config_toml("merge", gate, required_on)
    )
}

fn touch(markers: &TempDir, name: &str) -> String {
    format!("touch {}/{name}", markers.path().display())
}

fn ran(markers: &TempDir, name: &str) -> bool {
    markers.path().join(name).exists()
}

/// A lot worktree on `lot` at the base commit, and a directory for the gate's markers; the
/// gate is `touch <markers>/gate`, so an absent marker proves the gate never started.
fn setup(required_on: &str) -> (TempRepo, PathBuf, TempDir) {
    setup_prepared(required_on, |_| {})
}

/// `setup`, with `prepare` run on `main` (and committed) before the lot is created.
fn setup_prepared(
    required_on: &str,
    prepare: impl FnOnce(&TempRepo),
) -> (TempRepo, PathBuf, TempDir) {
    let markers = TempDir::new("catch-up-markers");
    let repo = base_repo(&toml(&touch(&markers, "gate"), required_on));
    prepare(&repo);
    repo.commit_all("chore: prepare the base");
    let lot = add_lot(&repo, "lot");
    (repo, lot, markers)
}

fn write_in(dir: &Path, rel: &str, contents: &str) {
    let target = dir.join(rel);
    assert!(fs::create_dir_all(target.parent().unwrap_or(dir)).is_ok());
    assert!(fs::write(&target, contents).is_ok(), "{}", target.display());
}

fn read_in(dir: &Path, rel: &str) -> String {
    fs::read_to_string(dir.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// A commit on `main`, checked out in the repository root.
fn advance_main(repo: &TempRepo, path: &str, contents: &str) -> String {
    repo.write(path, contents);
    repo.commit_all("chore: the base moves")
}

fn catch_up_of(report: &FinishReport) -> &CatchUpReport {
    match report.catch_up.as_ref() {
        Some(catch_up) => catch_up,
        None => panic!("no catch_up in {report:?}"),
    }
}

fn lock_path(repo: &TempRepo) -> PathBuf {
    repo.root().join(".git/kalibr/finish.lock")
}

#[test]
#[ignore = "slow"]
fn a_behind_branch_is_still_refused_by_default_and_a_branch_with_commits_even_with_catch_up() {
    let (repo, lot) = lot_repo(&config_toml("merge", "exit 0", ""), "lot");
    write_in(&lot, "docs/f.md", "lot\n");
    advance_main(&repo, "docs/base.md", "base\n");
    let before = state(&repo, &lot);

    let report = run_in(&lot, false);

    assert_failed(&report, FinishStep::PreFlight, R::BehindBase);
    assert_eq!(state(&repo, &lot), before);
    assert!(!lock_path(&repo).exists());
    assert_eq!((report.queue_wait_ms, report.queue_busy), (None, None));
    assert!(report.catch_up.is_none());

    // With `catch_up`, a lot that has a commit of its own is not fast-forwardable.
    let (repo, lot, _m) = setup("");
    write_in(&lot, "docs/f.md", "lot\n");
    repo.commit_all_in(&lot, "feat(core): a commit of the lot's own");
    advance_main(&repo, "docs/base.md", "base\n");
    let before = state(&repo, &lot);
    let report = run_in(&lot, false);
    assert_failed(&report, FinishStep::PreFlight, R::BehindBase);
    assert_eq!(state(&repo, &lot), before);
}

/// Two finishes started together on disjoint lots: the second waits for the lock, catches up
/// to what the first delivered and lands on top of it.
#[test]
#[ignore = "slow"]
fn two_finishes_started_together_are_serialized_and_each_lands_on_the_previous_tip() {
    let markers = TempDir::new("catch-up-queue");
    let gate = format!(
        "touch {}/$KALIBR_WORK_ITEM && sleep 0.4",
        markers.path().display()
    );
    let repo = base_repo(&toml(&gate, ""));
    repo.write_item("FEAT-2", "", "Body\n");
    repo.commit_all("chore: a second item");
    let initial = repo.git(&["rev-parse", "main"]);
    let (lot_a, lot_b) = (add_lot(&repo, "lot-a"), add_lot(&repo, "lot-b"));
    write_in(&lot_a, "docs/a.md", "a\n");
    write_in(&lot_b, "docs/b.md", "b\n");
    let (config_a, config_b) = (load_config(&lot_a), load_config(&lot_b));

    let (first, second) = std::thread::scope(|scope| {
        let a = scope.spawn(|| run_with(&lot_a, &config_a, "FEAT-1", MESSAGE, false));
        // The second starts once the first is inside its gate, holding the lock.
        let started = Instant::now();
        while !markers.path().join("FEAT-1").exists() {
            assert!(started.elapsed() < Duration::from_secs(20), "A never ran");
            std::thread::sleep(Duration::from_millis(5));
        }
        let b = scope.spawn(|| run_with(&lot_b, &config_b, "FEAT-2", MESSAGE, false));
        (a.join(), b.join())
    });
    let (Ok(first), Ok(second)) = (first, second) else {
        panic!("a finish panicked");
    };

    assert!(first.success && second.success, "{first:?} {second:?}");
    assert!(
        second.queue_wait_ms.is_some_and(|ms| ms >= 100),
        "{second:?}"
    );
    let a = first.commit.clone().unwrap_or_default();
    let b = second.commit.clone().unwrap_or_default();
    let caught_up = catch_up_of(&second);
    assert_eq!(
        (caught_up.from.as_str(), caught_up.to.as_str()),
        (initial.as_str(), a.as_str())
    );
    assert_eq!(repo.git(&["rev-parse", &format!("{a}^")]), initial);
    assert_eq!(repo.git(&["rev-parse", &format!("{b}^")]), a);
    assert_eq!(repo.git(&["rev-parse", "main"]), b);
    let delivered = delivered_ids(repo.root(), "Work-Item");
    assert!(delivered.is_ok_and(|ids| ids.contains("FEAT-1") && ids.contains("FEAT-2")));
}

/// The lot's work and the base's change are on disjoint paths: the branch is fast-forwarded,
/// the lot is delivered on top of the base, and the commit holds the lot only.
#[test]
#[ignore = "slow"]
fn a_lot_without_commits_is_fast_forwarded_and_delivered_on_top_of_the_base() {
    let (repo, lot, _m) = setup("");
    let initial = repo.git(&["rev-parse", "main"]);
    write_in(&lot, "docs/f.md", "lot\n");
    write_in(&lot, "docs/x.md", "edited by the lot\n");
    let tip = advance_main(&repo, "docs/base.md", "base\n");

    let report = run_in(&lot, false);

    assert!(report.success, "{report:?}");
    let caught_up = catch_up_of(&report);
    assert_eq!(
        (
            caught_up.from.as_str(),
            caught_up.to.as_str(),
            caught_up.applied
        ),
        (initial.as_str(), tip.as_str(), true)
    );
    let commit = report.commit.clone().unwrap_or_default();
    assert_eq!(repo.git(&["rev-parse", &format!("{commit}^")]), tip);
    assert_eq!(repo.git(&["rev-parse", "main"]), commit);
    assert_eq!(
        repo.git(&["diff-tree", "-r", "--name-status", &tip, &commit]),
        "A\tdocs/f.md\nD\tdocs/work-items/FEAT-1.md\nM\tdocs/x.md"
    );
    assert_eq!(report.commit_paths, ["docs/f.md", ITEM, "docs/x.md"]);
    assert!(report.queue_wait_ms.is_some());
}

/// `case` leaves the lot touching `path`, which the base changes (`docs/x.md`) or adds
/// (`docs/new.md`, `.env`): refused before anything changes, the state (raw working tree, raw
/// index, HEAD, refs, stash) identical afterwards.
fn conflicts_on(path: &str, case: impl FnOnce(&TempRepo, &Path)) {
    let (repo, lot, m) = setup("");
    case(&repo, &lot);
    repo.write("docs/x.md", "the base's\n");
    repo.write("docs/new.md", "the base's\n");
    repo.commit_all("chore: the base changes docs/x.md and adds docs/new.md");

    let report = assert_refused_unchanged_in(&repo, &lot, ID, R::CatchUpConflict);

    assert!(report.message.contains(path), "{}", report.message);
    assert!(!ran(&m, "gate"));
}

#[test]
#[ignore = "slow"]
fn an_edit_of_a_path_the_base_changes_is_a_catch_up_conflict() {
    conflicts_on("docs/x.md", |_, lot| {
        write_in(lot, "docs/x.md", "the lot's\n");
    });
}

#[test]
#[ignore = "slow"]
fn a_staged_change_of_a_path_the_base_changes_is_a_catch_up_conflict() {
    conflicts_on("docs/x.md", |repo, lot| {
        write_in(lot, "docs/x.md", "the lot's\n");
        repo.git_in(lot, &["add", "docs/x.md"]);
    });
}

#[test]
#[ignore = "slow"]
fn a_deletion_of_a_path_the_base_changes_is_a_catch_up_conflict() {
    conflicts_on("docs/x.md", |_, lot| {
        assert!(fs::remove_file(lot.join("docs/x.md")).is_ok());
    });
}

/// The tracked file replaced by a directory holding an untracked file: Git's own fast-forward
/// would destroy that file.
#[test]
#[ignore = "slow"]
fn a_type_change_of_a_path_the_base_changes_is_a_catch_up_conflict() {
    conflicts_on("docs/x.md", |_, lot| {
        assert!(fs::remove_file(lot.join("docs/x.md")).is_ok());
        write_in(lot, "docs/x.md/k", "untracked\n");
    });
}

#[test]
#[ignore = "slow"]
fn an_untracked_file_where_the_base_adds_one_is_a_catch_up_conflict() {
    conflicts_on("docs/new.md", |_, lot| {
        write_in(lot, "docs/new.md", "the lot's\n");
    });
}

#[test]
#[ignore = "slow"]
fn an_ignored_file_where_the_base_adds_one_is_a_catch_up_conflict() {
    conflicts_on(".env", |repo, lot| {
        write_in(lot, ".env", "secret\n");
        repo.write(".env", "the base's\n");
        repo.git(&["add", "-f", ".env"]);
    });
}

/// `git status` calls this lot clean (the filter maps its bytes back to what HEAD has), but the
/// bytes on disk are not HEAD's, and the base overwrites them.
#[test]
#[ignore = "slow"]
fn a_lossy_clean_filter_on_a_path_the_base_changes_is_a_catch_up_conflict() {
    conflicts_on("docs/x.md", |repo, lot| {
        let attributes = repo.root().join(".git");
        write_in(&attributes, "info/attributes", "docs/x.md filter=lossy\n");
        repo.git(&["config", "filter.lossy.clean", "tr A-Z a-z"]);
        write_in(lot, "docs/x.md", "DOC\n");
    });
}

/// A path the base adds below something the lot has in the way (a file, a symlink to a
/// directory) is a conflict in the dry run as in the real run: only proven absence passes.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_file_or_symlink_where_the_base_adds_a_directory_is_a_conflict_in_both_runs() {
    type Obstruct = fn(&Path);
    let obstructions: [Obstruct; 2] = [
        |lot| write_in(lot, "docs/new", "the lot's file\n"),
        |lot| assert!(std::os::unix::fs::symlink("docs", lot.join("docs/new")).is_ok()),
    ];
    for obstruct in obstructions {
        let (repo, lot, m) = setup("");
        obstruct(&lot);
        advance_main(&repo, "docs/new/y.md", "the base's\n");
        let before = state(&repo, &lot);

        let dry = run_in(&lot, true);

        assert_failed(&dry, FinishStep::PreFlight, R::CatchUpConflict);
        assert!(dry.message.contains("docs/new/y.md"), "{}", dry.message);
        assert_eq!(state(&repo, &lot), before);
        let real = assert_refused_unchanged_in(&repo, &lot, ID, R::CatchUpConflict);
        assert!(real.message.contains("docs/new/y.md"), "{}", real.message);
        assert!(!ran(&m, "gate"));
    }
}

/// The lot only has to be disjoint from the base: an untracked directory replacing a tracked
/// file, and an ignored file, are carried over byte for byte.
fn keeps_directory_and_ignored_file(configure: impl FnOnce(&TempRepo)) {
    let (repo, lot, _m) = setup("");
    configure(&repo);
    assert!(fs::remove_file(lot.join("crates/core/a.rs")).is_ok());
    write_in(&lot, "crates/core/a.rs/k", "untracked inside\n");
    write_in(&lot, ".env", "secret\n");
    advance_main(&repo, "docs/base.md", "base\n");

    let report = run_in(&lot, false);

    assert!(report.success, "{report:?}");
    assert_eq!(read_in(&lot, "crates/core/a.rs/k"), "untracked inside\n");
    assert_eq!(read_in(&lot, ".env"), "secret\n");
    assert_eq!(read_in(&lot, "docs/base.md"), "base\n");
}

#[test]
#[ignore = "slow"]
fn a_disjoint_lot_keeps_an_untracked_directory_in_place_of_a_tracked_file_and_an_ignored_file() {
    keeps_directory_and_ignored_file(|_| {});
}

/// The fast-forward is the same whatever the user configured for `git merge`: an autostash
/// would lose the directory above, a configured `--squash` would not move the branch.
#[test]
#[ignore = "slow"]
fn a_configured_autostash_or_squash_changes_nothing_about_the_fast_forward() {
    keeps_directory_and_ignored_file(|repo| {
        repo.git(&["config", "merge.autoStash", "true"]);
    });
    keeps_directory_and_ignored_file(|repo| {
        repo.git(&["config", "branch.lot.mergeoptions", "--squash"]);
    });
}

/// A disjoint base change can still change what the lot's files are for Git: a new ignore rule
/// hides an untracked file, a new attribute changes the bytes `git add` records. The delivery
/// would silently lack the implementation, so the effective delta must not drift.
#[test]
#[ignore = "slow"]
fn a_base_change_that_alters_what_git_sees_of_the_lot_is_refused_after_the_fast_forward() {
    let cases = [
        (".gitignore", "lotfile\n", "lotfile", "implementation\n"),
        (
            ".gitattributes",
            "docs/f.md text\n",
            "docs/f.md",
            "a\r\nb\r\n",
        ),
    ];
    for (base_file, base_contents, lot_file, lot_contents) in cases {
        let (repo, lot, m) = setup("");
        write_in(&lot, lot_file, lot_contents);
        let tip = advance_main(&repo, base_file, base_contents);

        let report = run_in(&lot, false);

        assert_failed(&report, FinishStep::PreFlight, R::CatchUpFailed);
        assert!(report.message.contains(lot_file), "{}", report.message);
        assert!(!ran(&m, "gate"), "{base_file}");
        assert_eq!(repo.git_in(&lot, &["rev-parse", "HEAD"]), tip);
        assert_eq!(read_in(&lot, lot_file), lot_contents);
        let hint = report.recovery_hint.unwrap_or_default();
        assert!(hint.contains("fast-forwarded"), "{hint}");
    }
}

/// A Git failure is a plain refusal only when it provably changed nothing. A ref lock makes Git
/// write the index and the working tree and then fail to move `HEAD`: the real state is named.
#[test]
#[ignore = "slow"]
fn a_git_failure_that_changed_the_index_is_a_catch_up_failed_naming_the_state() {
    let (repo, lot, m) = setup("");
    write_in(&lot, "docs/f.md", "lot\n");
    let before = repo.git_in(&lot, &["rev-parse", "HEAD"]);
    advance_main(&repo, "docs/base.md", "base\n");
    write_in(&repo.root().join(".git"), "refs/heads/lot.lock", "");

    let report = run_in(&lot, false);

    assert_failed(&report, FinishStep::PreFlight, R::CatchUpFailed);
    assert!(report.message.contains("index"), "{}", report.message);
    assert!(report.message.contains(&before), "{}", report.message);
    assert!(
        !report.message.contains("nothing was changed"),
        "{}",
        report.message
    );
    assert!(!catch_up_of(&report).applied);
    assert_eq!(read_in(&lot, "docs/f.md"), "lot\n");
    assert!(!ran(&m, "gate"));
}

/// Git fails partway through the checkout (a required smudge filter): `HEAD` and the index are
/// as before, but the files it wrote already are not. Only the working-tree proof, run again,
/// may call that a plain refusal; here it does not hold, so the report names the paths.
#[test]
#[ignore = "slow"]
fn a_checkout_that_fails_after_writing_files_is_a_catch_up_failed_naming_them() {
    let (repo, lot, m) = setup_prepared("", |repo| repo.write("docs/x.md", "old\n"));
    write_in(&lot, "docs/lot.md", "lot\n");
    repo.git(&["config", "filter.broken.smudge", "exit 1"]);
    repo.git(&["config", "filter.broken.clean", "cat"]);
    repo.git(&["config", "filter.broken.required", "true"]);
    repo.write(".gitattributes", "zz filter=broken\n");
    repo.write("docs/x.md", "base\n");
    repo.write("zz", "z\n");
    repo.commit_all("chore: the base changes docs/x.md and adds a file behind a filter");
    let (head, index) = (
        repo.git_in(&lot, &["rev-parse", "HEAD"]),
        fs::read(repo.root().join(".git/worktrees/lot-wt/index")).unwrap_or_default(),
    );

    let report = run_in(&lot, false);

    assert_failed(&report, FinishStep::PreFlight, R::CatchUpFailed);
    for needle in [
        ".gitattributes",
        "docs/x.md",
        "smudge filter broken failed",
        head.as_str(),
    ] {
        assert!(
            report.message.contains(needle),
            "{needle}: {}",
            report.message
        );
    }
    assert!(
        !report.message.contains("nothing was changed"),
        "{}",
        report.message
    );
    assert_eq!(repo.git_in(&lot, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        fs::read(repo.root().join(".git/worktrees/lot-wt/index")).unwrap_or_default(),
        index
    );
    assert_eq!(read_in(&lot, "docs/lot.md"), "lot\n");
    assert!(!ran(&m, "gate"));
}

/// A submodule declared `ignore = all` hides a gitlink change from a plain `diff-tree`: the
/// proof must still see it and refuse, in the dry run as in the real run.
#[test]
#[ignore = "slow"]
fn a_gitlink_the_base_changes_is_a_catch_up_conflict_even_under_ignore_all() {
    let markers = TempDir::new("catch-up-markers");
    let (repo, _) = submodule_repo_with(&toml(&touch(&markers, "gate"), ""));
    repo.git(&["checkout", "-q", "main"]);
    let lot = add_lot(&repo, "lot");
    repo.commit_empty_in(&repo.root().join("sub"), "sub: advance");
    repo.git(&["add", "-f", "sub"]);
    repo.commit_all("chore: the base advances the submodule");

    let before = state(&repo, &lot);
    let dry = run_in(&lot, true);
    assert_failed(&dry, FinishStep::PreFlight, R::CatchUpConflict);
    assert!(dry.message.contains("sub"), "{}", dry.message);
    assert_eq!(state(&repo, &lot), before);
    let real = assert_refused_unchanged_in(&repo, &lot, ID, R::CatchUpConflict);
    assert!(real.message.contains("sub"), "{}", real.message);
    assert!(!ran(&markers, "gate"));
}

/// Staged changes of paths the base leaves alone stay staged through the fast-forward and are
/// delivered; staging that differs from the working tree keeps its own refusal, ahead of
/// `behind_base`.
#[test]
#[ignore = "slow"]
fn a_disjoint_staged_change_is_delivered_and_a_partial_staging_keeps_its_refusal() {
    let (repo, lot, _m) = setup("");
    write_in(&lot, "docs/staged.md", "staged\n");
    repo.git_in(&lot, &["add", "docs/staged.md"]);
    advance_main(&repo, "docs/base.md", "base\n");
    let report = run_in(&lot, false);
    assert!(report.success, "{report:?}");
    assert_eq!(
        repo.git(&[
            "show",
            &format!(
                "{}:docs/staged.md",
                report.commit.clone().unwrap_or_default()
            )
        ]),
        "staged"
    );

    let (repo, lot, _m) = setup("");
    write_in(&lot, "docs/p.md", "v1\n");
    repo.git_in(&lot, &["add", "docs/p.md"]);
    write_in(&lot, "docs/p.md", "v2\n");
    advance_main(&repo, "docs/base.md", "base\n");
    let report = assert_refused_unchanged_in(&repo, &lot, ID, R::PartiallyStaged);
    assert!(report.message.contains("docs/p.md"), "{}", report.message);
}

/// The base changing the config or the open item's file is refused: the lot was prepared against
/// the old ones and is updated by hand.
#[test]
#[ignore = "slow"]
fn a_base_that_changes_the_config_or_the_open_item_is_refused_before_anything_changes() {
    type Case = fn(&TempRepo);
    let cases: [(&str, Case, &str); 3] = [
        (
            "the config",
            |repo| {
                let other = "base_branch = \"main\"\n";
                let config =
                    fs::read_to_string(repo.root().join(".delivery.toml")).unwrap_or_default();
                repo.write_config(&config.replace(other, "base_branch = \"trunk\"\n"));
                repo.commit_all("chore: the base retargets");
            },
            ".delivery.toml",
        ),
        (
            "the item edited",
            |repo| {
                repo.write_item(ID, "paths = [\"docs/**\"]", "Body\n");
                repo.commit_all("chore: the base restricts the item");
            },
            ITEM,
        ),
        (
            "the item deleted",
            |repo| {
                repo.git(&["rm", "-q", ITEM]);
                repo.commit_all("chore: the base drops the item");
            },
            ITEM,
        ),
    ];
    for (name, case, path) in cases {
        let (repo, lot, m) = setup("");
        write_in(&lot, "docs/f.md", "lot\n");
        case(&repo);

        let report = assert_refused_unchanged_in(&repo, &lot, ID, R::CatchUpRefused);

        assert!(report.message.contains(path), "{name}: {}", report.message);
        assert!(!ran(&m, "gate"), "{name}");
    }
}

/// The review policy is evaluated on the caught-up lot before the gate: a receipt survives (the
/// lot's own diff is the same), and a required review without one is refused before the gate is
/// spent, with the branch fast-forwarded and the lot on disk.
#[test]
#[ignore = "slow"]
fn the_review_is_decided_before_the_gate_on_the_caught_up_lot() {
    let m = TempDir::new("catch-up-markers");
    let (repo, lot) = lot_repo(&toml(&touch(&m, "gate"), REVIEWED), "lot");
    write_in(&lot, "crates/core/a.rs", "lot\n");
    assert_eq!(approve_in(&lot), ReviewStatus::Approved);
    advance_main(&repo, "docs/base.md", "base\n");
    let report = run_in(&lot, false);
    assert!(report.success && ran(&m, "gate"), "{report:?}");
    assert_eq!(report.review_status, Some(ReviewStatus::Approved));

    let m = TempDir::new("catch-up-markers");
    let (repo, lot) = lot_repo(&toml(&touch(&m, "gate"), REVIEWED), "lot");
    write_in(&lot, "crates/core/a.rs", "lot\n");
    let tip = advance_main(&repo, "docs/base.md", "base\n");
    let report = run_in(&lot, false);
    assert_failed(&report, FinishStep::PreFlight, R::ReviewNotSatisfied);
    assert!(!ran(&m, "gate"), "the gate was spent");
    assert_eq!(repo.git_in(&lot, &["rev-parse", "HEAD"]), tip);
    assert_eq!(read_in(&lot, "crates/core/a.rs"), "lot\n");
}

/// A base moved by a direct commit during the gate is refused before the commit: no delivery
/// commit exists, and the direct commit is on the base. A base deleted in the same window is the
/// same refusal, not a Git error.
#[test]
#[ignore = "slow"]
fn a_base_moved_during_the_gate_is_refused_before_the_commit() {
    let root = "$(git rev-parse --path-format=absolute --git-common-dir)/..";
    let moves = [
        format!("git -C {root} commit -q --allow-empty -m direct"),
        format!("git -C {root} update-ref -d refs/heads/main"),
    ];
    for (n, gate) in moves.iter().enumerate() {
        let (repo, lot) = lot_repo(&toml(gate, ""), "lot");
        write_in(&lot, "docs/f.md", "lot\n");
        advance_main(&repo, "docs/base.md", "base\n");

        let report = run_in(&lot, false);

        assert_failed(&report, FinishStep::Commit, R::RefMoved);
        assert!(report.commit.is_none(), "{report:?}");
        assert_eq!(
            repo.git(&["log", "--all", "--format=%H", "--grep=Work-Item:"]),
            ""
        );
        if n == 0 {
            assert_eq!(repo.git(&["log", "-1", "--format=%s", "main"]), "direct");
        }
    }
}

/// A dry run with the lock held by another finish reports the contention without waiting, and
/// the catch-up it would do; for a lot that the real run refuses, it gives the same reason. It
/// changes nothing.
#[test]
#[ignore = "slow"]
fn a_dry_run_reports_the_queue_and_the_catch_up_or_the_refusal_the_real_run_gives() {
    let (repo, lot, m) = setup("");
    write_in(&lot, "docs/f.md", "lot\n");
    let initial = repo.git_in(&lot, &["rev-parse", "HEAD"]);
    let tip = advance_main(&repo, "docs/base.md", "base\n");
    let path = lock_path(&repo);
    assert!(fs::create_dir_all(path.parent().unwrap_or(&path)).is_ok());
    let held = File::options().create(true).append(true).open(&path);
    let held = held.unwrap_or_else(|e| panic!("{e}"));
    assert!(held.lock().is_ok());
    let before = state(&repo, &lot);

    let report = run_in(&lot, true);

    assert!(report.success && report.dry_run, "{report:?}");
    assert_eq!(report.queue_busy, Some(true));
    assert_eq!(report.queue_wait_ms, None);
    let caught_up = catch_up_of(&report);
    assert_eq!(
        (
            caught_up.from.as_str(),
            caught_up.to.as_str(),
            caught_up.applied
        ),
        (initial.as_str(), tip.as_str(), false)
    );
    assert_eq!(state(&repo, &lot), before);
    drop(held);

    // The same lot with an edit of what the base changed: the refusal of the real run.
    write_in(&lot, "docs/base.md", "the lot's\n");
    let before = state(&repo, &lot);
    let report = run_in(&lot, true);
    assert_failed(&report, FinishStep::PreFlight, R::CatchUpConflict);
    assert!(
        report.message.contains("docs/base.md"),
        "{}",
        report.message
    );
    assert_eq!(state(&repo, &lot), before);
    assert!(!ran(&m, "gate"));
}

/// A refusal after the fast-forward says the real state, once, instead of "nothing was changed".
#[test]
#[ignore = "slow"]
fn a_refusal_after_the_fast_forward_says_the_branch_moved_and_the_lot_is_uncommitted() {
    let (repo, lot) = lot_repo(&toml("exit 1", ""), "lot");
    write_in(&lot, "docs/f.md", "lot\n");
    let tip = advance_main(&repo, "docs/base.md", "base\n");

    let report = run_in(&lot, false);

    assert_failed(&report, FinishStep::Gate, R::GateFailed);
    let hint = report.recovery_hint.unwrap_or_default();
    assert!(
        hint.starts_with(&format!(
            "the branch was fast-forwarded to {tip}; the lot is uncommitted in the working tree; nothing was committed. "
        )),
        "{hint}"
    );
    assert!(!hint.contains("nothing was changed"), "{hint}");
    assert_eq!(read_in(&lot, "docs/f.md"), "lot\n");
}

/// Git's executable bit is the owner bit: a lot that dropped it (the other bits stay, and
/// `core.filemode=false` hides the change from Git) is not what `HEAD` has, and the base's
/// checkout would put the mode back.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_dropped_owner_execute_bit_on_a_path_the_base_changes_is_a_catch_up_conflict() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, lot, m) = setup_prepared("", |repo| {
        repo.write("bin/run", "#!/bin/sh\n");
        let path = repo.root().join("bin/run");
        assert!(fs::set_permissions(path, fs::Permissions::from_mode(0o755)).is_ok());
    });
    // After the commit: with the setting off, `git add` would record the file as 100644.
    repo.git(&["config", "core.filemode", "false"]);
    assert!(fs::set_permissions(lot.join("bin/run"), fs::Permissions::from_mode(0o655)).is_ok());
    advance_main(&repo, "bin/run", "#!/bin/sh\necho base\n");

    let report = assert_refused_unchanged_in(&repo, &lot, ID, R::CatchUpConflict);

    assert!(report.message.contains("bin/run"), "{}", report.message);
    assert!(!ran(&m, "gate"));
}

/// A symlink target is compared in raw bytes: a lot whose target is the byte 0xff is not the
/// `HEAD` target holding the replacement character U+FFFD, which a lossy conversion would equate.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_symlink_target_that_differs_in_raw_bytes_is_a_catch_up_conflict() {
    use std::os::unix::ffi::OsStrExt;
    let (repo, lot, m) = setup_prepared("", |repo| {
        let link = repo.root().join("lnk");
        assert!(std::os::unix::fs::symlink("a\u{fffd}", link).is_ok());
    });
    assert!(fs::remove_file(lot.join("lnk")).is_ok());
    let raw = std::ffi::OsStr::from_bytes(b"a\xff");
    assert!(std::os::unix::fs::symlink(raw, lot.join("lnk")).is_ok());
    assert!(fs::remove_file(repo.root().join("lnk")).is_ok());
    assert!(std::os::unix::fs::symlink("elsewhere", repo.root().join("lnk")).is_ok());
    repo.commit_all("chore: the base retargets lnk");

    let dry = run_in(&lot, true);

    assert_failed(&dry, FinishStep::PreFlight, R::CatchUpConflict);
    assert!(dry.message.contains("lnk"), "{}", dry.message);
    let real = assert_refused_unchanged_in(&repo, &lot, ID, R::CatchUpConflict);
    assert!(real.message.contains("lnk"), "{}", real.message);
    assert!(!ran(&m, "gate"));
}

/// The review of a lot that will be caught up is not judged against the advanced base in a
/// dry run: the base alone changed the reviewed path, the lot's own diff does not touch it.
#[test]
#[ignore = "slow"]
fn a_dry_run_that_plans_a_catch_up_does_not_judge_the_old_lot_against_the_new_base() {
    let (repo, lot, _m) = setup(REVIEWED);
    write_in(&lot, "docs/f.md", "lot\n");
    advance_main(&repo, "crates/core/a.rs", "the base's\n");
    let before = state(&repo, &lot);

    let dry = run_in(&lot, true);

    assert!(dry.success, "{dry:?}");
    assert_eq!(dry.steps.len(), 5);
    assert_eq!(
        dry.steps[1].status,
        kalibr_core::finish::StepStatus::Planned
    );
    let review = &dry.steps[2];
    assert_eq!(review.step, FinishStep::ReviewCheck);
    assert_eq!(review.status, kalibr_core::finish::StepStatus::Planned);
    assert!(
        review
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("caught-up"),
        "{review:?}"
    );
    assert_eq!(state(&repo, &lot), before);
    let real = run_in(&lot, false);
    assert!(real.success, "{real:?}");
}

/// After the delivery commit exists the hint is the integration one, not the pre-commit one.
#[test]
#[ignore = "slow"]
fn a_hint_after_the_delivery_commit_is_the_integration_hint_not_the_uncommitted_one() {
    let gate =
        "touch $(git rev-parse --path-format=absolute --git-common-dir)/refs/heads/main.lock";
    let (repo, lot) = lot_repo(&toml(gate, ""), "lot");
    write_in(&lot, "docs/f.md", "lot\n");
    advance_main(&repo, "docs/base.md", "base\n");

    let report = run_in(&lot, false);

    assert_failed(&report, FinishStep::Integrate, R::GitError);
    assert!(report.commit.is_some(), "{report:?}");
    let hint = report.recovery_hint.unwrap_or_default();
    assert!(hint.contains("nothing was rolled back"), "{hint}");
    assert!(!hint.contains("uncommitted"), "{hint}");
}
