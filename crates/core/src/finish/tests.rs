use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::git::WorktreeEntry;
use crate::review::ReviewStatus;

use super::collisions::*;
use super::hints::*;
use super::inspect::*;
use super::validate::*;
use super::*;

/// A case-sensitive filesystem, as a stat answer.
fn exact_only(path: &Path) -> std::io::Result<()> {
    folding(path, |entry, name| entry == name)
}

/// A filesystem that ignores ASCII letter case, as a stat answer.
fn ascii_fold(path: &Path) -> std::io::Result<()> {
    folding(path, |entry, name| entry.eq_ignore_ascii_case(name))
}

/// `path` exists when some entry of its parent is `same` as its name (what a case-folding or
/// normalizing filesystem does); `NotFound` otherwise.
fn folding(path: &Path, same: impl Fn(&str, &str) -> bool) -> std::io::Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let parent = path.parent();
    if let (Some(name), Some(parent)) = (name, parent) {
        for entry in std::fs::read_dir(parent)?.flatten() {
            if same(&entry.file_name().to_string_lossy(), &name) {
                return Ok(());
            }
        }
    }
    Err(std::io::ErrorKind::NotFound.into())
}

#[test]
fn steps_run_in_the_documented_order_and_only_two_are_read_only() {
    let mut order = Vec::new();
    let mut cursor = Some(FinishStep::PreFlight);
    while let Some(step) = cursor {
        order.push(step);
        cursor = step.next();
    }
    assert_eq!(order, FinishStep::ALL.to_vec());
    assert_eq!(
        order.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        ["pre_flight", "gate", "review_check", "commit", "integrate"]
    );
    let read_only: Vec<_> = order.iter().filter(|s| s.runs_in_dry_run()).collect();
    assert_eq!(
        read_only,
        [&FinishStep::PreFlight, &FinishStep::ReviewCheck]
    );
}

#[test]
fn step_names_match_their_serialized_form() {
    for step in FinishStep::ALL {
        assert_eq!(
            serde_json::to_string(&step).ok(),
            Some(format!("\"{}\"", step.as_str()))
        );
    }
    for status in [
        StepStatus::Done,
        StepStatus::Planned,
        StepStatus::Failed,
        StepStatus::RolledBack,
        StepStatus::NotRun,
    ] {
        assert_eq!(
            serde_json::to_string(&status).ok(),
            Some(format!("\"{}\"", status.as_str()))
        );
    }
}

#[test]
fn accepts_conventional_headers() {
    for ok in [
        "feat(core): add atomic finish",
        "fix: handle empty input",
        "feat(core)!: drop the old flag",
        "chore(ci/deps): bump actions",
        "docs(backlog): add item\n\nBody paragraph.\n\nMore.",
        "feat(core): subject with: colon",
    ] {
        assert_eq!(validate_commit_message(ok), Ok(()), "{ok:?}");
    }
}

#[test]
fn rejects_malformed_headers_with_a_specific_reason() {
    let cases = [
        ("", "empty"),
        ("   ", "empty"),
        ("add x", "invalid commit header"),
        ("feat(core) add", "invalid commit header"),
        ("feat(core):x", "invalid commit header"),
        ("feat(core): ", "no subject"),
        ("feat(core):  padded", "no subject"),
        ("feat(): x", "invalid commit scope"),
        ("feat(a b): x", "invalid commit scope"),
        ("feat(a:b): x", "invalid commit scope"),
        ("feat(core: x", "invalid commit header"),
        ("Feat(core): x", "invalid commit type"),
        ("(core): x", "invalid commit type"),
        ("feat2(core): x", "invalid commit type"),
        ("feat(core): x\nbody without blank line", "blank line"),
        ("feat(core): bell\u{7}", "control characters"),
    ];
    for (message, expected) in cases {
        match validate_commit_message(message) {
            Err(problem) => assert!(
                problem.contains(expected),
                "{message:?}: `{problem}` should mention `{expected}`"
            ),
            Ok(()) => panic!("{message:?} must be rejected"),
        }
    }
}

#[test]
fn trailer_injection_is_found_case_insensitively_on_any_line() {
    let key = "Work-Item";
    assert_eq!(
        find_trailer_injection("feat: x\n\nbody\nWork-Item: B", key),
        Some(4)
    );
    assert_eq!(
        find_trailer_injection("feat: x\n\nwork-item : B", key),
        Some(3)
    );
    assert_eq!(
        find_trailer_injection("feat: x\n\nWORK-ITEM:B", key),
        Some(3)
    );
    assert_eq!(
        find_trailer_injection("Work-Item: first line", key),
        Some(1)
    );
    // A leading-whitespace lookalike is refused too.
    assert_eq!(
        find_trailer_injection("feat: x\n\n Work-Item: B", key),
        Some(3)
    );
    assert_eq!(
        find_trailer_injection("feat: x\n\n\t  work-item:B", key),
        Some(3)
    );
}

#[test]
fn text_that_merely_mentions_the_trailer_is_not_an_injection() {
    let key = "Work-Item";
    for ok in [
        "feat(core): add Work-Item support",
        "feat: x\n\nThe Work-Item: trailer is added later",
        "feat: x\n\nWork-Items: other key",
        "feat: x\n\nSigned-off-by: Someone <a@b.c>",
    ] {
        assert_eq!(find_trailer_injection(ok, key), None, "{ok:?}");
    }
}

#[test]
fn the_commit_message_ends_with_exactly_one_kalibr_trailer_paragraph() {
    assert_eq!(
        build_commit_message("feat(core): x\n\nBody.\n\n", "Work-Item", "A-1"),
        "feat(core): x\n\nBody.\n\nWork-Item: A-1\n"
    );
    assert_eq!(
        build_commit_message("feat(core): x", "Ship-It", "A-1"),
        "feat(core): x\n\nShip-It: A-1\n"
    );
}

#[test]
fn credentials_in_a_url_never_survive_redaction() {
    assert_eq!(
        redact_url("https://user:s3cret@host.example/org/repo.git"),
        "https://***@host.example/org/repo.git"
    );
    assert_eq!(
        redact_url("https://token@host.example"),
        "https://***@host.example"
    );
    for plain in [
        "https://host.example/repo.git",
        "git@host.example:org/repo.git",
        "/srv/git/repo.git",
        "https://host.example/a@b",
    ] {
        assert_eq!(redact_url(plain), plain);
    }
}

fn status(raw: &str) -> StatusSummary {
    classify_status(raw)
}

#[test]
fn clean_status_is_not_dirty() {
    assert!(!status("").is_dirty());
}

#[test]
fn every_porcelain_v2_state_is_a_violation_in_exactly_one_bucket() {
    let s = status(
        "? new.txt\x001 .M N... 100644 100644 100644 a b edit.rs\x001 MM N... 100644 100644 100644 a b both.rs\x001 A. N... 000000 100644 100644 a b docs/work-items/A.md\x001 M. N... 100644 100644 100644 a b src/staged.rs\0u UU N... 100644 100644 100644 100644 a b c conflict.rs\0",
    );
    assert_eq!(s.untracked, ["new.txt"]);
    assert_eq!(s.unstaged, ["edit.rs", "both.rs"]);
    assert_eq!(s.staged, ["docs/work-items/A.md", "src/staged.rs"]);
    assert_eq!(s.unmerged, ["conflict.rs"]);
    assert!(s.is_dirty());
}

#[test]
fn a_rename_entry_consumes_its_origin_field_and_submodule_changes_count() {
    let s = status(
        "2 R. N... 100644 100644 100644 a b R100 b.md\0a.md\0? c.txt\x001 .M S.M. 160000 160000 160000 a b sub\0",
    );
    assert_eq!(s.staged, ["b.md"]);
    assert_eq!(s.untracked, ["c.txt"]);
    assert_eq!(s.unstaged, ["sub"]);
}

#[test]
fn describe_names_every_violation_and_caps_the_path_list() {
    let raw: String =
        (0..7).map(|i| format!("? f{i}\0")).collect::<String>() + "1 .M N... 1 1 1 a b a.rs\0";
    let text = status(&raw).describe();
    assert!(text.contains("unstaged changes: a.rs"), "{text}");
    assert!(
        text.contains("untracked files: f0, f1, f2, f3, f4 (+2 more)"),
        "{text}"
    );
}

#[test]
fn operation_markers_are_selected_in_a_fixed_order() {
    assert_eq!(markers_where(|_| false), Vec::<String>::new());
    assert_eq!(
        markers_where(|m| matches!(m, "BISECT_LOG" | "rebase-apply")),
        ["rebase-apply", "BISECT_LOG"]
    );
    assert_eq!(markers_where(|_| true).len(), OPERATION_MARKERS.len());
    assert!(rebase_targets(
        &["refs/heads/main\n".to_string()],
        "refs/heads/main"
    ));
    assert!(!rebase_targets(
        &["refs/heads/other\n".to_string()],
        "refs/heads/main"
    ));
    assert!(!rebase_targets(&[], "refs/heads/main"));
}

fn err_of<T: std::fmt::Debug, E>(result: std::result::Result<T, E>) -> E {
    match result {
        Err(err) => err,
        Ok(value) => panic!("expected an error, got {value:?}"),
    }
}

fn refs(lines: &[(&str, &str, &str)]) -> RefTable {
    RefTable::parse(
        &lines
            .iter()
            .map(|(n, o, s)| format!("{n}\0{o}\0{s}\n"))
            .collect::<String>(),
    )
}

fn config(raw: &[(&str, &str, &str)]) -> Vec<ConfigEntry> {
    raw.iter()
        .map(|(scope, key, value)| ConfigEntry {
            scope: (*scope).to_string(),
            key: (*key).to_string(),
            value: Some((*value).to_string()),
        })
        .collect()
}

fn facts<'a>(
    refs: &'a RefTable,
    index: &'a str,
    config: &'a [ConfigEntry],
    holders: usize,
) -> RepoFacts<'a> {
    RepoFacts {
        refs,
        head_ref: "refs/heads/feature",
        base_ref: "refs/heads/main",
        index,
        config,
        base_holders: holders,
        feature_elsewhere: 0,
        graft_file: None,
        aliased_worktree: None,
    }
}

const PLAIN_REFS: [(&str, &str, &str); 2] = [
    ("refs/heads/feature", "a", ""),
    ("refs/heads/main", "b", ""),
];

#[test]
fn a_plain_repository_is_supported() {
    let table = refs(&PLAIN_REFS);
    let index = "H 100644 abc 0\tdocs/x.md\0";
    assert_eq!(unsupported_feature(&facts(&table, index, &[], 1)), None);
}

#[test]
fn every_unsupported_feature_is_named_precisely() {
    let plain = refs(&PLAIN_REFS);
    let index = "H 100644 abc 0\tf\0";
    let message = |table: &RefTable, index: &str, config: &[ConfigEntry], holders| {
        unsupported_feature(&facts(table, index, config, holders)).unwrap_or_default()
    };

    let mut with_replace = PLAIN_REFS.to_vec();
    with_replace.push(("refs/replace/abc", "c", ""));
    assert!(message(&refs(&with_replace), index, &[], 1).contains("refs/replace/abc"),);

    let symbolic_head = refs(&[
        ("refs/heads/feature", "a", "refs/heads/other"),
        ("refs/heads/main", "b", ""),
    ]);
    assert!(message(&symbolic_head, index, &[], 1).contains("current branch"));
    let symbolic_base = refs(&[
        ("refs/heads/feature", "a", ""),
        ("refs/heads/main", "b", "refs/heads/other"),
    ]);
    assert!(message(&symbolic_base, index, &[], 1).contains("base"));

    let flagged = "h 100644 abc 0\ta.rs\0S 100644 abc 0\tb.rs\0H 100644 abc 0\tc.rs\0";
    let text = message(&plain, flagged, &[], 1);
    assert!(text.contains("a.rs (assume-unchanged)"), "{text}");
    assert!(text.contains("b.rs (skip-worktree)"), "{text}");
    assert!(!text.contains("c.rs"), "{text}");

    let sparse = config(&[("local", "core.sparsecheckout", "true")]);
    assert!(message(&plain, index, &sparse, 1).contains("sparse checkout"));
    let sparse_off = config(&[("local", "core.sparsecheckout", "false")]);
    assert_eq!(
        unsupported_feature(&facts(&plain, index, &sparse_off, 1)),
        None
    );

    assert!(message(&plain, index, &[], 2).contains("2 worktrees"));

    let elsewhere = RepoFacts {
        feature_elsewhere: 1,
        ..facts(&plain, index, &[], 1)
    };
    let text = unsupported_feature(&elsewhere).unwrap_or_default();
    assert!(
        text.contains("also checked out in 1 other worktree"),
        "{text}"
    );
    let grafted = RepoFacts {
        graft_file: Some("/r/.git/info/grafts"),
        ..facts(&plain, index, &[], 1)
    };
    let text = unsupported_feature(&grafted).unwrap_or_default();
    assert!(
        text.contains("graft file `/r/.git/info/grafts` is active"),
        "{text}"
    );
}

#[test]
fn head_files_and_git_versions_are_read_exactly() {
    let head = |text: &str| parse_head_file(Some(text));
    assert_eq!(
        head("ref: refs/heads/feature\n"),
        HeadFile::Symbolic("refs/heads/feature".to_string())
    );
    // Only the first target: an alias is not resolved.
    assert_eq!(
        head("ref: refs/heads/alias"),
        HeadFile::Symbolic("refs/heads/alias".to_string())
    );
    assert_eq!(head(&format!("{}\n", "a".repeat(40))), HeadFile::Detached);
    assert_eq!(head(&format!("{}\n", "b".repeat(64))), HeadFile::Detached);
    for unknown in [
        "ref: refs/heads/.invalid\n",
        "ref: nowhere\n",
        "garbage",
        "",
    ] {
        assert_eq!(head(unknown), HeadFile::Unknown, "{unknown}");
    }
    assert_eq!(parse_head_file(None), HeadFile::Unknown);

    assert_eq!(
        parse_git_version("git version 2.54.0 (Apple Git-157)\n"),
        Some((2, 54))
    );
    assert_eq!(parse_git_version("git version 2.39.5\n"), Some((2, 39)));
    assert_eq!(parse_git_version("git version 2.7"), Some((2, 7)));
    assert!((2, 38) < (2, 39) && parse_git_version("git version 2.38.1") < Some((2, 39)));
    assert_eq!(parse_git_version("something else"), None);
}

#[test]
fn a_base_holder_must_be_a_plain_exact_checkout() {
    let holder = Path::new("/w");
    let with = |head_ref: &str, index: &str| Snapshot {
        head_ref: head_ref.to_string(),
        index: index.to_string(),
        ..snapshot()
    };
    let plain = "H 100644 a 0\tf\0";
    let check = |snap: &Snapshot, sparse| holder_problem(holder, snap, "refs/heads/main", sparse);
    assert_eq!(check(&with("refs/heads/main", plain), false), None);
    let alias = check(&with("refs/heads/Main", plain), false).unwrap_or_default();
    assert!(
        alias.contains("`refs/heads/Main`, not exactly `refs/heads/main`"),
        "{alias}"
    );
    let hidden = check(&with("refs/heads/main", "h 100644 a 0\tf\0"), false).unwrap_or_default();
    assert!(hidden.contains("f (assume-unchanged)"), "{hidden}");
    assert!(check(&with("refs/heads/main", "S 100644 a 0\tf\0"), false).is_some());
    let sparse = check(&with("refs/heads/main", plain), true).unwrap_or_default();
    assert!(sparse.contains("sparse checkout"), "{sparse}");
}

#[test]
fn after_a_push_the_feature_ref_and_every_other_branch_must_be_unchanged() {
    let heads = |feature: (&str, &str), main: &str| {
        refs(&[
            ("refs/heads/feature", feature.0, feature.1),
            ("refs/heads/main", main, ""),
        ])
    };
    let before = heads(("old", ""), "m0");
    let problem =
        |after: &RefTable| post_push_problem(Some(&before), after, "refs/heads/feature", "new");
    assert_eq!(problem(&heads(("new", ""), "m0")), None);
    // Another writer moved the feature branch, or turned it into a symbolic ref.
    let moved = problem(&heads(("other", ""), "m0")).unwrap_or_default();
    assert!(
        moved.contains("no longer matches the finish commit new: it is other"),
        "{moved}"
    );
    let symref = problem(&heads(("new", "refs/heads/x"), "m0")).unwrap_or_default();
    assert!(
        symref.contains("a symbolic ref to refs/heads/x"),
        "{symref}"
    );
    // The push wrote a local branch.
    let others = problem(&heads(("new", ""), "m1")).unwrap_or_default();
    assert!(
        others.contains("local branches changed during it: ~refs/heads/main"),
        "{others}"
    );
    // Without a pre-push table only the feature ref can be judged.
    assert_eq!(
        post_push_problem(None, &heads(("new", ""), "m1"), "refs/heads/feature", "new"),
        None
    );
}

#[test]
fn a_moved_ref_is_unexpected_even_when_a_symbolic_ref_resolves_to_the_right_object() {
    let heads = refs(&[
        ("refs/heads/a", "n1", ""),
        ("refs/heads/b", "n2", "refs/heads/a"),
        ("refs/heads/c", "other", ""),
    ]);
    assert_eq!(unexpected_ref(&heads, &[("refs/heads/a", "n1")]), None);
    let symbolic = unexpected_ref(&heads, &[("refs/heads/b", "n2")]).unwrap_or_default();
    assert!(
        symbolic.contains("a symbolic ref to refs/heads/a"),
        "{symbolic}"
    );
    let moved = unexpected_ref(&heads, &[("refs/heads/a", "n1"), ("refs/heads/c", "n3")])
        .unwrap_or_default();
    assert!(
        moved.contains("refs/heads/c changed") && moved.contains("other"),
        "{moved}"
    );
}

#[test]
fn worktree_holders_are_matched_by_the_exact_branch_name() {
    let entry = |branch: Option<&str>, prunable: bool| WorktreeEntry {
        path: PathBuf::from("/w"),
        branch: branch.map(str::to_string),
        head: Some("a".to_string()),
        prunable,
    };
    let all = [
        entry(Some("refs/heads/main"), false),
        entry(Some("refs/heads/Main"), false),
        entry(Some("refs/heads/main"), true),
        entry(None, false),
    ];
    assert_eq!(holders_of(&all, "refs/heads/main").len(), 1);
    assert!(holders_of(&all, "refs/heads/other").is_empty());
}

#[test]
fn a_worktree_on_a_branch_only_the_filesystem_resolves_is_refused() {
    let heads = refs(&[
        ("refs/heads/stable", "a", ""),
        ("refs/heads/feature", "b", ""),
    ]);
    let zero = "0".repeat(40);
    let wt = |branch: Option<&str>, head: Option<&str>, prunable: bool| WorktreeEntry {
        path: PathBuf::from("/w/second"),
        branch: branch.map(str::to_string),
        head: head.map(str::to_string),
        prunable,
    };
    // `refs/heads/\u{17f}table` resolves (to `stable`, through a folding disk): refused.
    let aliased = [wt(Some("refs/heads/\u{17f}table"), Some("a"), false)];
    let why = aliased_head(&aliased, &heads).unwrap_or_default();
    assert!(
        why.contains("/w/second") && why.contains("\u{17f}table"),
        "{why}"
    );
    // The same for a letter-case spelling and a final-sigma spelling of another branch.
    assert!(aliased_head(&[wt(Some("refs/heads/Stable"), Some("a"), false)], &heads).is_some());
    assert!(aliased_head(&[wt(Some("refs/heads/\u{3c2}"), Some("a"), false)], &heads).is_some());
    // Exact spellings, a detached HEAD, a genuinely unborn branch and a prunable entry are not.
    for fine in [
        wt(Some("refs/heads/stable"), Some("a"), false),
        wt(None, Some("a"), false),
        wt(Some("refs/heads/new"), Some(&zero), false),
        wt(Some("refs/heads/new"), None, false),
        wt(Some("refs/heads/\u{17f}table"), Some("a"), true),
    ] {
        assert_eq!(
            aliased_head(std::slice::from_ref(&fine), &heads),
            None,
            "{fine:?}"
        );
    }
    // It is a repository feature: `unsupported_feature` names it.
    let mut f = facts(&heads, "H 100644 a 0\tf\0", &[], 1);
    f.aliased_worktree = Some(why.clone());
    assert_eq!(unsupported_feature(&f), Some(why));
}

#[test]
fn only_a_graft_file_with_an_effective_line_is_active() {
    let fs = Scratch::new();
    let write = |name: &str, text: &str| {
        assert!(std::fs::write(fs.0.join(name), text).is_ok());
        fs.0.join(name)
    };
    assert!(active_graft_file(&fs.0.join("missing")).is_none());
    assert!(active_graft_file(&write("empty", "")).is_none());
    assert!(active_graft_file(&write("comments", "# note\n\n  \n")).is_none());
    assert!(active_graft_file(&write("live", "# note\nabc def\n")).is_some());
    // Unreadable (a directory) fails closed.
    assert!(std::fs::create_dir(fs.0.join("dir")).is_ok());
    assert!(active_graft_file(&fs.0.join("dir")).is_some());
}

#[test]
fn raw_listings_are_parsed_with_modes_and_gitlinks_by_mode() {
    let raw = ":100644 100644 a1 b1 M\0docs/x.md\0:160000 160000 a2 b2 M\0vendor/sub\0:000000 160000 0 b3 A\0new-sub\0:100644 000000 a4 0 D\0gone.md\0";
    let changes = parse_raw_changes(raw);
    assert_eq!(changes.len(), 4);
    assert_eq!(gitlink_paths(&changes), ["vendor/sub", "new-sub"]);
    assert!(gitlink_paths(&parse_raw_changes(":100644 100644 a b M\0x\0")).is_empty());
    assert!(parse_raw_changes("").is_empty());
    // Seen from the other tree: kinds swap, modes and ids swap, and `after` follows.
    let deleted = &changes[3];
    assert_eq!(deleted.after(), None);
    let restored = deleted.inverse();
    assert_eq!(restored.kind, 'A');
    assert_eq!(restored.after(), Some(("100644", "a4")));
    assert_eq!(restored.inverse(), *deleted);
    assert_eq!(changes[0].inverse().kind, 'M');
}

#[test]
fn config_is_parsed_with_scopes_and_last_value_wins() {
    let raw = "global\0core.sparsecheckout\nfalse\0local\0core.sparsecheckout\nTrue\0local\0remote.o.fetch\n+refs/heads/*:refs/remotes/o/*\0local\0flag\0";
    let entries = parse_config(raw);
    assert_eq!(entries.len(), 4);
    assert_eq!(config_last(&entries, "core.sparsecheckout"), Some("True"));
    assert!(config_is_true(&entries, "core.sparsecheckout"));
    assert!(config_is_true(&entries, "flag"), "a bare key is true");
    assert!(!config_is_true(&entries, "missing"));
    assert_eq!(
        config_values(&entries, "remote.o.fetch"),
        ["+refs/heads/*:refs/remotes/o/*"]
    );
    let text = local_config_text(&entries);
    assert!(text.contains("core.sparsecheckout=True"), "{text}");
    assert!(
        !text.contains("=false"),
        "global scope is not part of the snapshot: {text}"
    );
}

#[test]
fn the_remote_name_comes_from_the_branch_then_origin() {
    let entries = config(&[("local", "branch.a/b.remote", "up")]);
    assert_eq!(remote_name_for(&entries, "a/b"), "up");
    assert_eq!(remote_name_for(&entries, "other"), "origin");
}

#[test]
fn a_remote_must_be_listed_pushable_and_not_mirror_local_branches() {
    let known = vec!["origin".to_string(), "team/up".to_string()];
    let entries = config(&[
        (
            "local",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ),
        ("local", "remote.mirror.fetch", "+refs/heads/*:refs/heads/*"),
    ]);
    assert_eq!(check_remote_name("origin", &known, &entries), Ok(()));
    // A name that contains `/` is validated against `git remote`, not by its shape.
    assert_eq!(check_remote_name("team/up", &known, &entries), Ok(()));
    for (name, expected) in [
        (".", "not a pushable remote"),
        ("-x", "not a pushable remote"),
        ("nope", "not configured"),
    ] {
        let err = err_of(check_remote_name(name, &known, &entries));
        assert!(err.contains(expected), "{name}: {err}");
    }
    let mirror = vec!["mirror".to_string()];
    let err = err_of(check_remote_name("mirror", &mirror, &entries));
    assert!(err.contains("fetches into refs/heads/"), "{err}");
    assert!(fetch_maps_into_heads("refs/heads/x:refs/heads/y"));
    assert!(!fetch_maps_into_heads("+refs/tags/*:refs/tags/*"));
    assert!(!fetch_maps_into_heads("refs/heads/main"));
}

#[test]
fn exactly_one_usable_push_url_is_required() {
    assert_eq!(
        single_push_url(&["/srv/a.git".to_string()]),
        Ok("/srv/a.git".to_string())
    );
    assert!(err_of(single_push_url(&[])).contains("no push URL"));
    let two = ["/a".to_string(), "/b".to_string()];
    assert!(err_of(single_push_url(&two)).contains("2 push URLs"));
    let dash = err_of(single_push_url(&["--upload-pack=x".to_string()]));
    assert!(dash.contains("unusable"), "{dash}");
    assert!(single_push_url(&[String::new()]).is_err());
    // Credentials never reach the message.
    let secret = err_of(single_push_url(&["-https://u:p@h/x".to_string()]));
    assert!(!secret.contains("u:p"), "{secret}");
}

#[test]
fn index_flags_and_differences_are_read_per_path() {
    let a = "H 100644 a 0\tx\0H 100644 b 0\ty\0";
    let b = "h 100644 a 0\tx\0H 100644 b 0\ty\0H 100644 c 0\tz\0";
    assert_eq!(index_diff_paths(a, a), Vec::<String>::new());
    assert_eq!(index_diff_paths(a, b), ["x", "z"]);
    assert_eq!(index_diff_paths(b, a), ["x", "z"]);
    assert_eq!(index_flagged_paths(b), ["x (assume-unchanged)"]);
}

#[test]
fn ref_tables_diff_by_name_and_kind() {
    let before = refs(&[("refs/heads/a", "1", ""), ("refs/stash", "s", "")]);
    let after = refs(&[("refs/heads/a", "2", ""), ("refs/notes/commits", "n", "")]);
    assert_eq!(
        RefTable::diff(&before, &after),
        ["~refs/heads/a", "+refs/notes/commits", "-refs/stash"]
    );
    assert!(RefTable::diff(&before, &before).is_empty());
}

fn snapshot() -> Snapshot {
    Snapshot {
        git_dir: PathBuf::from("/r/.git"),
        common_dir: PathBuf::from("/r/.git"),
        head_ref: "refs/heads/feature".to_string(),
        head_oid: "aaa".to_string(),
        index: "H 100644 abc 0\tf\0".to_string(),
        status: String::new(),
    }
}

fn capture() -> Capture {
    Capture {
        top: snapshot(),
        refs: "refs/heads/feature\0aaa\0\n".to_string(),
        markers: Vec::new(),
        worktrees: "worktree /r\0\0".to_string(),
        config: "core.bare=false".to_string(),
    }
}

#[test]
fn identical_captures_have_no_changes() {
    assert!(describe_changes(&capture(), &capture()).is_empty());
}

#[test]
fn each_gate_side_effect_category_is_named() {
    let before = capture();
    let mut after = capture();
    after.top.head_ref = "refs/heads/other".to_string();
    after.top.head_oid = "bbb".to_string();
    after.top.index = "h 100644 abc 0\tf\0".to_string();
    after.top.status = "? junk\0".to_string();
    after.refs = "refs/heads/feature\0aaa\0\nrefs/stash\0s\0\n".to_string();
    after.markers = vec!["MERGE_HEAD".to_string()];
    after.worktrees = "worktree /r\0\0worktree /x\0\0".to_string();
    after.config = "core.bare=false\nuser.name=x".to_string();
    let changes = describe_changes(&before, &after);
    let joined = changes.join("\n");
    assert_eq!(changes.len(), 8, "{joined}");
    for expected in [
        "`refs/heads/feature` to `refs/heads/other`",
        "aaa to bbb",
        "refs changed: +refs/stash",
        "the index changed: f",
        "untracked files: junk",
        "operation markers changed (now: MERGE_HEAD)",
        "worktrees changed",
        "configuration changed (local/worktree scope): user.name",
    ] {
        assert!(joined.contains(expected), "{expected} not in\n{joined}");
    }
}

#[test]
fn snapshot_differences_name_head_index_and_status() {
    assert!(snapshot_differences(&snapshot(), &snapshot()).is_empty());
    let mut now = snapshot();
    now.head_oid = "zzz".to_string();
    now.index = String::new();
    now.status = "? stray\0".to_string();
    let text = snapshot_differences(&snapshot(), &now).join("; ");
    assert!(text.contains("HEAD is zzz, expected aaa"), "{text}");
    assert!(text.contains("index differs: f"), "{text}");
    assert!(text.contains("untracked files: stray"), "{text}");
}

#[test]
fn the_reviewed_tree_must_be_the_commit_candidate() {
    assert_eq!(candidate_mismatch("t1", "t1"), None);
    let why = candidate_mismatch("t1", "t2").unwrap_or_default();
    assert!(why.contains("t1") && why.contains("t2"), "{why}");
}

#[test]
fn a_raw_commit_must_match_the_built_message_byte_for_byte() {
    let message = "feat: x\n\nWork-Item: A\n";
    let good =
        format!("tree T\nparent P\nauthor a <a> 1 +0000\ncommitter c <c> 1 +0000\n\n{message}");
    assert_eq!(check_raw_commit(&good, "T", "P", message), Ok(()));
    let cases = [
        (good.replace("tree T", "tree U"), "tree"),
        (good.replace("parent P", "parent Q"), "parents"),
        (
            good.replace("parent P\n", "parent P\nparent Q\n"),
            "parents",
        ),
        (
            good.replace("\n\nfeat", "\nencoding ISO-8859-1\n\nfeat"),
            "encoding",
        ),
        (good.replace("committer", "gpgsig x\ncommitter"), "gpgsig"),
        (good.replace("Work-Item: A", "Work-Item: B"), "differs"),
        (good.replace("x\n\nWork", "x\r\n\nWork"), "differs"),
        ("tree T\nparent P\n".to_string(), "no message"),
    ];
    for (raw, expected) in cases {
        let err = err_of(check_raw_commit(&raw, "T", "P", message));
        assert!(err.contains(expected), "{expected}: {err}");
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("kalibr-finish-unit-{}-{seq}", std::process::id()));
        assert!(std::fs::create_dir_all(&path).is_ok());
        Self(path)
    }

    fn touch(&self, rel: &str) {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            assert!(std::fs::create_dir_all(parent).is_ok());
        }
        assert!(std::fs::write(path, "x").is_ok());
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn change(kind: char, path: &str) -> PathChange {
    let (old_mode, old_oid) = if kind == 'A' {
        ("000000", "0")
    } else {
        ("100644", "o")
    };
    let (new_mode, new_oid) = if kind == 'D' {
        ("000000", "0")
    } else {
        ("100644", "n")
    };
    PathChange {
        kind,
        path: path.to_string(),
        old_mode: old_mode.to_string(),
        new_mode: new_mode.to_string(),
        old_oid: old_oid.to_string(),
        new_oid: new_oid.to_string(),
    }
}

fn tracked(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|p| (*p).to_string()).collect()
}

#[test]
fn collisions_cover_the_path_every_ancestor_and_letter_case() {
    let fs = Scratch::new();
    fs.touch("docs/new.md");
    fs.touch("flat");
    fs.touch("Mixed/x.md");
    fs.touch("docs/kept.md");
    let changes = [
        change('A', "docs/new.md"),
        change('A', "flat/inside.md"),
        change('A', "mixed/y.md"),
        change('M', "docs/kept.md"),
        change('D', "docs/gone.md"),
        change('A', "docs/fresh.md"),
    ];
    let found = find_collisions_with(
        &fs.0,
        &changes,
        &tracked(&["docs", "docs/kept.md", "Mixed", "Mixed/x.md"]),
        &ascii_fold,
    );
    let text = found.join("\n");
    assert!(
        text.contains("`docs/new.md` already exists and is not tracked"),
        "{text}"
    );
    assert!(
        text.contains("`flat` is an untracked file in the way"),
        "{text}"
    );
    assert!(
        text.contains("`mixed` differs only by letter case"),
        "{text}"
    );
    assert_eq!(found.len(), 3, "{text}");
    assert!(find_collisions_with(&fs.0, &[], &BTreeSet::new(), &ascii_fold).is_empty());
    // A case-sensitive disk has no alias: `mixed` simply does not exist.
    let exact = find_collisions_with(
        &fs.0,
        &changes,
        &tracked(&["docs", "docs/kept.md"]),
        &exact_only,
    );
    assert_eq!(exact.len(), 2, "{exact:?}");
}

#[test]
fn a_directory_that_becomes_a_file_may_hold_nothing_untracked() {
    let fs = Scratch::new();
    fs.touch("folder/a");
    fs.touch("folder/secret");
    fs.touch("folder/sub/b");
    fs.touch("folder/sub/ignored");
    // The feature replaces `folder` by a file: `folder/a` is deleted, `folder` added.
    let changes = [
        change('D', "folder/a"),
        change('D', "folder/sub/b"),
        change('A', "folder"),
    ];
    let base = tracked(&["folder", "folder/a", "folder/sub", "folder/sub/b"]);
    let found = find_collisions(&fs.0, &changes, &base);
    let text = found.join("\n");
    assert!(text.contains("`folder/secret` is not tracked"), "{text}");
    assert!(
        text.contains("`folder/sub/ignored` is not tracked"),
        "{text}"
    );
    assert_eq!(found.len(), 2, "{text}");
    // With only tracked contents the replacement is fine.
    assert!(std::fs::remove_file(fs.0.join("folder/secret")).is_ok());
    assert!(std::fs::remove_file(fs.0.join("folder/sub/ignored")).is_ok());
    assert!(find_collisions(&fs.0, &changes, &base).is_empty());
}

#[test]
fn a_path_component_is_exact_absent_an_alias_or_unreadable_as_the_filesystem_answers() {
    use std::io::{Error, ErrorKind};
    let names = |list: &[&str]| -> Vec<OsString> { list.iter().map(OsString::from).collect() };
    let listed = names(&["Code", "caf\u{65}\u{301}", "\u{3c2}"]);
    // Byte-equal name: no question is asked of the filesystem.
    let exact = classify_name(&listed, "Code", || panic!("an exact name needs no stat"));
    assert_eq!(exact, NameVerdict::Exact);
    // Not listed and `NotFound`: truly absent.
    let absent = classify_name(&listed, "docs", || Err(ErrorKind::NotFound.into()));
    assert_eq!(absent, NameVerdict::Absent);
    // Not listed but the filesystem resolves it: an alias. Only ASCII-case aliases are named.
    assert_eq!(
        classify_name(&listed, "code", || Ok(())),
        NameVerdict::Alias(Some("Code".to_string()))
    );
    // Unicode normalisation and final sigma are aliases finish cannot attribute.
    assert_eq!(
        classify_name(&listed, "caf\u{e9}", || Ok(())),
        NameVerdict::Alias(None)
    );
    assert_eq!(
        classify_name(&listed, "\u{3c3}", || Ok(())),
        NameVerdict::Alias(None)
    );
    // Any other error proves nothing.
    let denied = classify_name(&listed, "x", || {
        Err(Error::from(ErrorKind::PermissionDenied))
    });
    assert!(matches!(denied, NameVerdict::Unreadable(_)), "{denied:?}");
}

#[test]
fn an_alias_that_is_not_an_ascii_case_spelling_of_removed_tracked_content_is_refused() {
    let fs = Scratch::new();
    // On disk (as a normalizing, folding filesystem would have it): NFD `café` and `ς`,
    // each holding an ignored `secret`. Incoming: the NFC `café/secret` and `σ/secret`.
    let (nfd, nfc) = ("caf\u{65}\u{301}", "caf\u{e9}");
    let (final_sigma, sigma) = ("\u{3c2}", "\u{3c3}");
    fs.touch(&format!("{nfd}/secret"));
    fs.touch(&format!("{final_sigma}/secret"));
    let same = |entry: &str, name: &str| {
        let canon = |s: &str| s.replace(nfd, nfc).replace(final_sigma, sigma);
        canon(entry) == canon(name)
    };
    let stat = |path: &Path| folding(path, same);
    for (incoming, existing) in [(nfc, nfd), (sigma, final_sigma)] {
        let changes = [change('A', &format!("{incoming}/secret"))];
        let found = find_collisions_with(&fs.0, &changes, &BTreeSet::new(), &stat);
        assert_eq!(found.len(), 1, "{incoming}: {found:?}");
        assert!(
            found[0].contains(&format!("`{incoming}`"))
                && found[0].contains("filesystem treats it as an existing"),
            "{existing}: {found:?}"
        );
        // Even when the existing entry is tracked and removed: not an ASCII-case spelling.
        let tracked = tracked(&[existing, &format!("{existing}/secret")]);
        let removed = [
            change('D', &format!("{existing}/secret")),
            changes[0].clone(),
        ];
        assert_eq!(
            find_collisions_with(&fs.0, &removed, &tracked, &stat).len(),
            1,
            "{incoming}"
        );
    }
}

#[test]
fn a_letter_case_alias_that_goes_away_must_hold_nothing_untracked() {
    // Base: tracked `folder/a`, ignored `folder/secret`. The feature removes `folder/a` and
    // adds `FOLDER/secret`: on a disk that folds case it would be written over `secret`.
    let fs = Scratch::new();
    fs.touch("folder/a");
    fs.touch("folder/secret");
    let changes = [change('D', "folder/a"), change('A', "FOLDER/secret")];
    let base = tracked(&["folder", "folder/a"]);
    let found = find_collisions_with(&fs.0, &changes, &base, &ascii_fold);
    let text = found.join("\n");
    assert!(text.contains("`folder/secret` is not tracked"), "{text}");
    // Every entry below the alias is a tracked file the change removes: a plain rename.
    assert!(std::fs::remove_file(fs.0.join("folder/secret")).is_ok());
    assert!(find_collisions_with(&fs.0, &changes, &base, &ascii_fold).is_empty());
    // A file alias needs no listing, and an untracked one is not "going away".
    fs.touch("code");
    let rename = [change('D', "code"), change('A', "CODE")];
    assert!(find_collisions_with(&fs.0, &rename, &tracked(&["code"]), &ascii_fold).is_empty());
    assert_eq!(
        find_collisions_with(&fs.0, &rename, &BTreeSet::new(), &ascii_fold).len(),
        1
    );
}

#[cfg(unix)]
#[test]
fn an_entry_that_cannot_be_inspected_is_a_refusal_not_an_absence() {
    use std::os::unix::fs::PermissionsExt;
    let fs = Scratch::new();
    fs.touch("ignored/file.md");
    let dir = fs.0.join("ignored");
    // Traversable but not listable: the file is there, the listing fails.
    assert!(std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o311)).is_ok());
    let listable = std::fs::read_dir(&dir).is_ok();
    let found = find_collisions(&fs.0, &[change('A', "ignored/file.md")], &BTreeSet::new());
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));
    if listable {
        return; // running as root: permissions do not apply
    }
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("cannot list"), "{found:?}");
    // A directory that does not exist proves absence.
    assert!(
        find_collisions(&fs.0, &[change('A', "nowhere/file.md")], &BTreeSet::new(),).is_empty()
    );
}

#[test]
fn a_case_only_rename_is_a_collision_only_when_the_old_entry_stays() {
    let fs = Scratch::new();
    fs.touch("code/x.rs");
    fs.touch("code/y.rs");
    let rename = [
        change('D', "code/x.rs"),
        change('D', "code/y.rs"),
        change('A', "CODE/x.rs"),
    ];
    let all_files = tracked(&["code", "code/x.rs", "code/y.rs"]);
    // The whole old directory goes away: fine on either kind of disk.
    assert!(find_collisions_with(&fs.0, &rename, &all_files, &ascii_fold).is_empty());
    assert!(find_collisions(&fs.0, &rename, &all_files).is_empty());
    // `code/y.rs` stays, so `CODE` really collides with `code` on a folding disk.
    let stays = [change('D', "code/x.rs"), change('A', "CODE/x.rs")];
    let found = find_collisions_with(&fs.0, &stays, &all_files, &ascii_fold);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("differs only by letter case"),
        "{found:?}"
    );
    assert!(find_collisions_with(&fs.0, &stays, &all_files, &exact_only).is_empty());
    // An entry the base does not track would be written over: also a collision.
    let untracked = find_collisions_with(
        &fs.0,
        &rename,
        &tracked(&["code", "code/x.rs"]),
        &ascii_fold,
    );
    assert_eq!(untracked.len(), 1, "{untracked:?}");
    assert!(
        untracked[0].contains("`code/y.rs` is not tracked"),
        "{untracked:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_symlink_in_the_ancestry_is_a_collision_unless_the_base_tracks_it() {
    let fs = Scratch::new();
    assert!(std::os::unix::fs::symlink("/tmp", fs.0.join("link")).is_ok());
    let changes = [change('A', "link/file.md")];
    let found = find_collisions(&fs.0, &changes, &BTreeSet::new());
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("`link` is a symlink"), "{found:?}");
    assert!(find_collisions(&fs.0, &changes, &tracked(&["link"])).is_empty());
}

#[test]
fn push_outcome_follows_the_remote_not_the_exit_code() {
    let new = "n";
    assert_eq!(
        classify_push_outcome(Some("p"), Some(Some("n")), new),
        PushOutcome::Pushed
    );
    assert_eq!(
        classify_push_outcome(None, Some(Some("n")), new),
        PushOutcome::Pushed
    );
    assert_eq!(
        classify_push_outcome(Some("p"), Some(Some("p")), new),
        PushOutcome::NotUpdated
    );
    assert_eq!(
        classify_push_outcome(None, Some(None), new),
        PushOutcome::NotUpdated
    );
    for (pre, post) in [
        (Some("p"), Some(Some("x"))),
        (Some("p"), Some(None)),
        (None, Some(Some("x"))),
        (Some("p"), None),
    ] {
        assert_eq!(classify_push_outcome(pre, post, new), PushOutcome::Unknown);
    }
}

#[test]
fn remote_ref_value_matches_the_exact_ref_only() {
    let listing =
        "aaa\trefs/heads/feature-2\nbbb\trefs/heads/feature\nccc\trefs/tags/refs/heads/feature\n";
    assert_eq!(
        remote_ref_value(listing, "refs/heads/feature").as_deref(),
        Some("bbb")
    );
    assert_eq!(remote_ref_value(listing, "refs/heads/missing"), None);
    assert_eq!(remote_ref_value("", "refs/heads/feature"), None);
}

#[test]
fn rejected_push_lines_come_from_the_porcelain_flag_column() {
    let porcelain = "To /r/remote.git\n*\trefs/heads/new:refs/heads/new\t[new branch]\n!\trefs/heads/feature:refs/heads/feature\t[rejected] (non-fast-forward)\nDone\n";
    assert_eq!(
        rejected_push_lines(porcelain),
        ["refs/heads/feature:refs/heads/feature [rejected] (non-fast-forward)"]
    );
    assert!(rejected_push_lines("Done\n").is_empty());
}

fn ctx() -> HintContext {
    HintContext {
        work_item: "ITEM-1".to_string(),
        trailer: "Work-Item".to_string(),
        head_ref: "refs/heads/feature".to_string(),
        base_ref: "refs/heads/main".to_string(),
        items_dir: "docs/work-items".to_string(),
        remote: "origin".to_string(),
        base_worktree: "/r/main".to_string(),
        review_status: Some(ReviewStatus::Required),
        commit: "def456".to_string(),
        ..HintContext::default()
    }
}

#[test]
fn reason_names_are_distinct_snake_case_and_cover_the_contract() {
    let mut seen = BTreeSet::new();
    for reason in FailureReason::ALL {
        let json = serde_json::to_string(&reason).unwrap_or_default();
        let name = json.trim_matches('"');
        assert!(
            !name.is_empty()
                && name.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                && !name.starts_with('_')
                && !name.ends_with('_'),
            "{json}"
        );
        assert!(seen.insert(name.to_string()), "duplicate {name}");
    }
    for required in [
        "behind_base",
        "merge_commits_in_branch",
        "base_not_local_branch",
        "operation_in_progress",
        "gate_side_effects",
        "trailer_in_message",
        "unsupported_repository",
        "sync_failed",
        "push_rejected",
        "push_outcome_unknown",
        "rollback_failed",
    ] {
        assert!(seen.contains(required), "{required}");
    }
}

#[test]
fn every_reason_has_a_distinct_hint_without_unfilled_placeholders() {
    let mut seen = BTreeSet::new();
    for reason in FailureReason::ALL {
        let hint = recovery_hint(reason, &ctx());
        assert!(!hint.is_empty(), "{reason:?}");
        assert!(
            !hint.contains('{') && !hint.contains('}'),
            "{reason:?}: {hint}"
        );
        assert!(
            seen.insert(hint),
            "{reason:?} repeats another reason's hint"
        );
    }
}

#[test]
fn hints_shell_quote_every_name_they_embed() {
    let mut c = ctx();
    c.head_ref = "refs/heads/it's a branch".to_string();
    c.base_worktree = "/tmp/my worktree".to_string();
    let behind = recovery_hint(FailureReason::BehindBase, &c);
    assert!(behind.contains("'it'\\''s a branch'"), "{behind}");
    let dirty = recovery_hint(FailureReason::IntegrateTargetDirty, &c);
    assert!(dirty.contains("'/tmp/my worktree'"), "{dirty}");
}

#[test]
fn behind_base_hint_never_offers_to_rewrite_history_itself() {
    let hint = recovery_hint(FailureReason::BehindBase, &ctx());
    assert!(hint.contains("git rebase refs/heads/main"), "{hint}");
    assert!(hint.contains("re-run the gate and the review"), "{hint}");
    assert!(hint.contains("finish never rewrites history"), "{hint}");
}

#[test]
fn a_rejected_push_says_fetch_and_inspect_and_never_claims_a_force_is_safe() {
    let plain = recovery_hint(FailureReason::PushRejected, &ctx());
    assert!(plain.contains("git fetch origin"), "{plain}");
    assert!(plain.contains("inspect"), "{plain}");
    assert!(!plain.contains("force"), "{plain}");
    let mut c = ctx();
    c.remote_tip = Some("abc123".to_string());
    let lease = recovery_hint(FailureReason::PushRejected, &c);
    assert!(
        lease.contains("Only if you intend to replace the remote history"),
        "{lease}"
    );
    assert!(
        lease.contains(
            "--force-with-lease=refs/heads/feature:abc123 --no-follow-tags origin refs/heads/feature:refs/heads/feature"
        ),
        "{lease}"
    );
    assert!(!lease.contains("safe"), "{lease}");
    for reason in FailureReason::ALL {
        assert!(
            !recovery_hint(reason, &c).contains("--force "),
            "{reason:?}"
        );
    }
}

#[test]
fn the_hint_reports_a_rollback_only_when_it_was_verified_and_nothing_was_preserved() {
    let mut c = ctx();
    assert!(!recovery_hint(FailureReason::RefMoved, &c).contains("restored and verified"));
    c.rolled_back = true;
    assert!(recovery_hint(FailureReason::RefMoved, &c).contains("restored and verified"));
    c.rolled_back = false;
    c.notes =
        vec!["refs/heads/main was moved to X by another writer and was left alone".to_string()];
    let hint = recovery_hint(FailureReason::RefMoved, &c);
    assert!(!hint.contains("restored and verified"), "{hint}");
    assert!(hint.contains("another writer"), "{hint}");
}

fn snapshot_with(index: &str, head_oid: &str) -> Snapshot {
    Snapshot {
        index: index.to_string(),
        head_oid: head_oid.to_string(),
        ..snapshot()
    }
}

#[test]
fn repair_commands_come_only_from_what_is_observed_after_the_rollback() {
    let refs = [
        RefObservation {
            name: "refs/heads/feature".to_string(),
            old: "old".to_string(),
            new: "new".to_string(),
            observed: Some("old".to_string()),
        },
        RefObservation {
            name: "refs/heads/main".to_string(),
            old: "m0".to_string(),
            new: "new".to_string(),
            observed: Some("new".to_string()),
        },
    ];
    let before = snapshot_with("H 100644 a 0\tdocs/f.md\0H 100644 b 0\titem.md\0", "old");
    let wt = WorktreeObservation {
        ref_name: "refs/heads/feature".to_string(),
        dir: PathBuf::from("/r/wt 1"),
        before: before.clone(),
        now: Some(snapshot_with("H 100644 a 0\tdocs/f.md\0", "old")),
        new: "new".to_string(),
        owned: vec![change('D', "item.md")],
    };
    let (commands, notes) = repair_plan(&refs, std::slice::from_ref(&wt));
    // The feature CAS already completed: omitted. The base CAS did not: present.
    assert_eq!(
        commands,
        [
            "git update-ref --no-deref refs/heads/main m0 new",
            "git --literal-pathspecs -C '/r/wt 1' reset -q old -- item.md",
        ]
    );
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn repair_never_touches_a_worktree_finish_no_longer_owns_or_a_ref_someone_else_moved() {
    let refs = [RefObservation {
        name: "refs/heads/main".to_string(),
        old: "m0".to_string(),
        new: "new".to_string(),
        observed: Some("theirs".to_string()),
    }];
    let before = snapshot_with("H 100644 a 0\tf\0", "m0");
    let moved_head = WorktreeObservation {
        ref_name: "refs/heads/main".to_string(),
        dir: PathBuf::from("/r/main"),
        before: before.clone(),
        now: Some(snapshot_with("", "theirs")),
        new: "new".to_string(),
        owned: vec![change('D', "f")],
    };
    let unreadable = WorktreeObservation {
        ref_name: "refs/heads/main".to_string(),
        dir: PathBuf::from("/r/gone"),
        before,
        now: None,
        new: "new".to_string(),
        owned: Vec::new(),
    };
    let (commands, notes) = repair_plan(&refs, &[moved_head, unreadable]);
    assert!(commands.is_empty(), "{commands:?}");
    let text = notes.join("\n");
    assert!(
        text.contains("refs/heads/main was moved to theirs by another writer"),
        "{text}"
    );
    assert!(text.contains("no longer owns"), "{text}");
    assert!(text.contains("could not be inspected"), "{text}");
}

#[test]
fn repair_touches_only_paths_finish_changed_and_still_owns_and_never_replaces_the_index() {
    let refs = [RefObservation {
        name: "refs/heads/feature".to_string(),
        old: "old".to_string(),
        new: "new".to_string(),
        observed: Some("old".to_string()),
    }];
    // Before: three tracked entries. Now: the item is gone (finish's doing), `theirs.md`
    // was unstaged by another writer, and `kept.md` was restaged with different content.
    let before = snapshot_with(
        "H 100644 a 0\ttheirs.md\0H 100644 b 0\titem.md\0H 100644 c 0\tkept.md\0",
        "old",
    );
    let now = snapshot_with("H 100644 z 0\tkept.md\0", "old");
    let mut modified = change('M', "kept.md");
    modified.new_oid = "c2".to_string();
    let wt = WorktreeObservation {
        ref_name: "refs/heads/feature".to_string(),
        dir: PathBuf::from("/r"),
        before,
        now: Some(now),
        new: "new".to_string(),
        owned: vec![change('D', "item.md"), modified],
    };
    let (commands, notes) = repair_plan(&refs, std::slice::from_ref(&wt));
    assert_eq!(
        commands,
        ["git --literal-pathspecs -C /r reset -q old -- item.md"]
    );
    let text = notes.join("\n");
    assert!(text.contains("has changes finish did not make"), "{text}");
    assert!(
        text.contains("theirs.md") && text.contains("kept.md"),
        "{text}"
    );
    assert!(commands.iter().all(|c| !c.contains("read-tree")));

    // A long list is chunked, never replaced by a whole-index command.
    let many: Vec<PathChange> = (0..120).map(|n| change('D', &format!("p{n}"))).collect();
    let index: String = (0..120).map(|n| format!("H 100644 a 0\tp{n}\0")).collect();
    let wide = WorktreeObservation {
        ref_name: "refs/heads/feature".to_string(),
        dir: PathBuf::from("/r"),
        before: snapshot_with(&index, "old"),
        now: Some(snapshot_with("", "old")),
        new: "new".to_string(),
        owned: many,
    };
    let (commands, notes) = repair_plan(&refs, &[wide]);
    assert_eq!(commands.len(), 3, "{commands:?}");
    assert!(commands.iter().all(|c| c.contains("reset -q old --")));
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn repair_after_a_ref_that_is_still_ours_orders_the_cas_before_the_index_repair() {
    let refs = [RefObservation {
        name: "refs/heads/feature".to_string(),
        old: "old".to_string(),
        new: "new".to_string(),
        observed: Some("new".to_string()),
    }];
    let wt = WorktreeObservation {
        ref_name: "refs/heads/feature".to_string(),
        dir: PathBuf::from("/r"),
        before: snapshot_with("H 100644 a 0\tf\0", "old"),
        now: Some(snapshot_with("", "new")),
        new: "new".to_string(),
        owned: vec![change('D', "f")],
    };
    let (commands, _) = repair_plan(&refs, &[wt]);
    assert_eq!(commands.len(), 2, "{commands:?}");
    assert!(commands[0].starts_with("git update-ref --no-deref refs/heads/feature old new"));
    assert!(commands[1].contains("reset -q old -- f"), "{commands:?}");
}

#[test]
fn a_kept_commit_is_undone_with_a_cas_and_a_guarded_two_tree_update() {
    let commands = manual_revert("refs/heads/feature", "old", "new", Path::new("/r/wt 1"));
    assert_eq!(
        commands,
        [
            "git update-ref --no-deref refs/heads/feature old new",
            "git -C '/r/wt 1' read-tree -m -u new old"
        ]
    );
    assert!(commands.iter().all(|c| !c.contains("--reset")));
}

#[test]
fn push_outcome_unknown_names_the_remote_check_and_the_local_undo() {
    let mut c = ctx();
    c.manual_commands = manual_revert("refs/heads/feature", "old", "new", Path::new("/r"));
    let hint = recovery_hint(FailureReason::PushOutcomeUnknown, &c);
    assert!(
        hint.contains("git ls-remote origin refs/heads/feature"),
        "{hint}"
    );
    assert!(
        hint.contains("git update-ref --no-deref refs/heads/feature old new"),
        "{hint}"
    );
}

#[test]
fn a_published_commit_is_never_undone_by_a_hint_and_an_unowned_state_gets_no_command() {
    let mut c = ctx();
    c.commit = "abc".to_string();
    c.published = true;
    let hint = recovery_hint(FailureReason::RefMoved, &c);
    assert!(hint.contains("already has the finish commit abc"), "{hint}");
    assert!(
        !hint.contains("update-ref") && !hint.contains("read-tree") && !hint.contains("reset"),
        "{hint}"
    );
    // Outcome unknown and nothing owned: the remote check stays, the undo does not.
    let unknown = recovery_hint(FailureReason::PushOutcomeUnknown, &ctx());
    assert!(unknown.contains("git ls-remote"), "{unknown}");
    assert!(
        unknown.contains("No command to undo the local commit is generated"),
        "{unknown}"
    );
    assert!(!unknown.contains("Commands:"), "{unknown}");
}

#[test]
fn repair_never_resets_a_worktree_whose_branch_became_a_symbolic_ref() {
    // The feature ref is now a symbolic ref: HEAD still resolves to the finish commit, but
    // the branch is not finish's to move and the checkout behind it is not either.
    let refs = [RefObservation {
        name: "refs/heads/feature".to_string(),
        old: "old".to_string(),
        new: "new".to_string(),
        observed: Some("a symbolic ref to refs/heads/other".to_string()),
    }];
    let wt = WorktreeObservation {
        dir: PathBuf::from("/r"),
        ref_name: "refs/heads/feature".to_string(),
        before: snapshot_with("H 100644 a 0\titem.md\0", "old"),
        now: Some(snapshot_with("", "new")),
        new: "new".to_string(),
        owned: vec![change('D', "item.md")],
    };
    let (commands, notes) = repair_plan(&refs, &[wt]);
    assert!(commands.is_empty(), "{commands:?}");
    let text = notes.join("\n");
    assert!(
        text.contains("a symbolic ref to refs/heads/other"),
        "{text}"
    );
    assert!(text.contains("no longer owns"), "{text}");
}

#[test]
fn a_git_older_than_2_39_is_an_unsupported_repository_not_a_git_error() {
    let failure = git_version_failure("git version 2.38.1").map(|f| (f.reason, f.message));
    assert_eq!(
        failure.as_ref().map(|f| f.0),
        Some(FailureReason::UnsupportedRepository)
    );
    assert!(failure.is_some_and(|f| f.1.contains("2.39")));
    assert!(git_version_failure("git version 2.39.0").is_none());
    assert!(git_version_failure("git version 3.0.0").is_none());
    assert!(git_version_failure("not git output").is_none());
}

#[test]
fn the_base_must_be_spelled_as_exactly_one_local_branch() {
    let heads = refs(&[
        ("refs/heads/main", "m", ""),
        ("refs/heads/Dev", "d", ""),
        ("refs/heads/feature/x", "f", ""),
    ]);
    let reason = |base: &str| {
        base_ref_of(base)
            .and_then(|base_ref| pinned_base_oid(&heads, &base_ref))
            .map_err(|f| (f.reason, f.message))
    };
    assert_eq!(reason("main").ok().as_deref(), Some("m"));
    assert_eq!(reason("Dev").ok().as_deref(), Some("d"));
    assert_eq!(reason("feature/x").ok().as_deref(), Some("f"));
    // A full ref, a tag or remote branch, another letter case, a revision expression, an
    // option, an unknown name and a prefix of a real branch: all `base_not_local_branch`.
    for base in [
        "refs/heads/main",
        "v1.0",
        "origin/main",
        "Main",
        "dev",
        "main~1",
        "main^",
        "-main",
        "~main",
        "nope",
        "feature",
        "",
    ] {
        assert_eq!(
            reason(base).map_err(|e| e.0),
            Err(FailureReason::BaseNotLocalBranch),
            "`{base}`"
        );
    }
    let full = reason("refs/heads/main")
        .err()
        .map(|e| e.1)
        .unwrap_or_default();
    assert!(full.contains("is a full ref"), "{full}");
    let unknown = reason("Main").err().map(|e| e.1).unwrap_or_default();
    assert!(
        unknown.contains("not one of the local branches"),
        "{unknown}"
    );
}

#[test]
fn reasons_and_methods_serialize_in_snake_case() {
    assert_eq!(
        serde_json::to_string(&FailureReason::GateSideEffects)
            .ok()
            .as_deref(),
        Some("\"gate_side_effects\"")
    );
    assert_eq!(
        serde_json::to_string(&MergeMethod::WorktreeSync)
            .ok()
            .as_deref(),
        Some("\"worktree_sync\"")
    );
}
