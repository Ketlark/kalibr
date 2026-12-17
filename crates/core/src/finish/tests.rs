use crate::review::ReviewIssue;

use super::validate::*;
use super::*;

#[test]
fn steps_run_in_the_documented_order_and_only_two_are_read_only() {
    assert_eq!(
        FinishStep::ALL.map(FinishStep::as_str),
        ["pre_flight", "gate", "review_check", "commit", "integrate"]
    );
    let read_only: Vec<_> = FinishStep::ALL
        .into_iter()
        .filter(|s| s.runs_in_dry_run())
        .collect();
    assert_eq!(read_only, [FinishStep::PreFlight, FinishStep::ReviewCheck]);
}

#[test]
fn step_and_status_names_match_their_serialized_form() {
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
        StepStatus::NotRun,
    ] {
        assert_eq!(
            serde_json::to_string(&status).ok(),
            Some(format!("\"{}\"", status.as_str()))
        );
    }
}

#[test]
fn reasons_and_methods_serialize_in_snake_case() {
    use FailureReason as R;
    for (reason, name) in [
        (R::InvalidMessage, "invalid_message"),
        (R::TrailerInMessage, "trailer_in_message"),
        (R::InvalidAttribution, "invalid_attribution"),
        (R::InvalidWaiver, "invalid_waiver"),
        (R::WaiverNotApplicable, "waiver_not_applicable"),
        (R::GateNotConfigured, "gate_not_configured"),
        (R::WorkItemUnavailable, "work_item_unavailable"),
        (R::HeadUnavailable, "head_unavailable"),
        (R::BaseNotLocalBranch, "base_not_local_branch"),
        (R::OnBaseBranch, "on_base_branch"),
        (R::OperationInProgress, "operation_in_progress"),
        (R::UnmergedIndex, "unmerged_index"),
        (R::HiddenIndexState, "hidden_index_state"),
        (R::WorkItemModified, "work_item_modified"),
        (R::PartiallyStaged, "partially_staged"),
        (R::DirtyWorkingTree, "dirty_working_tree"),
        (R::PathOutsideItem, "path_outside_item"),
        (R::BehindBase, "behind_base"),
        (R::CatchUpConflict, "catch_up_conflict"),
        (R::CatchUpRefused, "catch_up_refused"),
        (R::CatchUpFailed, "catch_up_failed"),
        (R::RemoteUnavailable, "remote_unavailable"),
        (R::MessageRejected, "message_rejected"),
        (R::GateFailed, "gate_failed"),
        (R::GateError, "gate_error"),
        (R::GateSideEffects, "gate_side_effects"),
        (R::ReviewNotSatisfied, "review_not_satisfied"),
        (R::ReviewUnavailable, "review_unavailable"),
        (R::ReviewChanged, "review_changed"),
        (R::CommitFailed, "commit_failed"),
        (R::RefMoved, "ref_moved"),
        (R::IntegrateTargetDirty, "integrate_target_dirty"),
        (R::PushRejected, "push_rejected"),
        (R::GitError, "git_error"),
    ] {
        assert_eq!(
            serde_json::to_string(&reason).ok(),
            Some(format!("\"{name}\"")),
            "{reason:?}"
        );
        assert!(!default_hint(reason).is_empty(), "{reason:?}");
    }
    for (method, name) in [
        (MergeMethod::CurrentBranch, "current_branch"),
        (MergeMethod::WorktreeSync, "worktree_sync"),
        (MergeMethod::UpdateRef, "update_ref"),
    ] {
        assert_eq!(
            serde_json::to_string(&method).ok(),
            Some(format!("\"{name}\""))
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

/// The line [`find_reserved_trailer_injection`] reports.
fn find_trailer_injection(message: &str, trailer: &str) -> Option<usize> {
    find_reserved_trailer_injection(message, trailer).map(|(line, _)| line)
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
fn reserved_trailer_injection_catches_delivery_and_review_trailers() {
    for (msg, expected) in [
        ("feat: x\n\nWork-Item: B", Some((3, "Work-Item"))),
        (
            "feat: x\n\nImpl-Model: claude-opus",
            Some((3, "Impl-Model")),
        ),
        (
            "feat: x\n\n  impl-model : claude-opus",
            Some((3, "Impl-Model")),
        ),
        (
            "feat: x\n\nReviewer-Model: gpt-5",
            Some((3, "Reviewer-Model")),
        ),
        ("feat: x\n\n\treview-rounds: 2", Some((3, "Review-Rounds"))),
        (
            "feat: x\n\nReview-Issues: tests",
            Some((3, "Review-Issues")),
        ),
        (
            "feat: x\n\n  review-issues : bug,tests",
            Some((3, "Review-Issues")),
        ),
        ("feat: x\n\nImpl-Thinking: high", Some((3, "Impl-Thinking"))),
        (
            "feat: x\n\n  impl-thinking : low",
            Some((3, "Impl-Thinking")),
        ),
        (
            "feat: x\n\nReviewer-Thinking: medium",
            Some((3, "Reviewer-Thinking")),
        ),
        (
            "feat: x\n\n\treviewer-thinking: max",
            Some((3, "Reviewer-Thinking")),
        ),
        (
            "feat: x\n\nReview-Waived: no logic",
            Some((3, "Review-Waived")),
        ),
        (
            "feat: x\n\n  review-waived : data only",
            Some((3, "Review-Waived")),
        ),
        ("feat: x\n\nThe Impl-Model: trailer is added later", None),
    ] {
        assert_eq!(
            find_reserved_trailer_injection(msg, "Work-Item"),
            expected,
            "{msg:?}"
        );
    }
}

#[test]
fn the_commit_message_ends_with_exactly_one_kalibr_trailer_paragraph() {
    assert_eq!(
        build_commit_message(
            "feat(core): x\n\nBody.\n\n",
            "Work-Item",
            "A-1",
            None,
            None,
            None
        ),
        "feat(core): x\n\nBody.\n\nWork-Item: A-1\n"
    );
    assert_eq!(
        build_commit_message("feat(core): x", "Ship-It", "A-1", None, None, None),
        "feat(core): x\n\nShip-It: A-1\n"
    );
    let review = ReviewTrailers {
        impl_model: "claude-opus".to_string(),
        reviewer_model: "gpt-5".to_string(),
        review_rounds: 2,
        review_issues: Vec::new(),
        impl_thinking: None,
        reviewer_thinking: None,
    };
    assert_eq!(
        build_commit_message(
            "feat(core): x",
            "Work-Item",
            "A-1",
            Some(&review),
            None,
            None
        ),
        "feat(core): x\n\nWork-Item: A-1\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 2\n"
    );
    let with_issues = ReviewTrailers {
        review_issues: vec![ReviewIssue::Bug, ReviewIssue::Tests],
        ..review.clone()
    };
    assert_eq!(
        build_commit_message(
            "feat(core): x",
            "Work-Item",
            "A-1",
            Some(&with_issues),
            None,
            None
        ),
        "feat(core): x\n\nWork-Item: A-1\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 2\nReview-Issues: bug,tests\n"
    );
    let with_both_thinking = ReviewTrailers {
        impl_thinking: Some("high".to_string()),
        reviewer_thinking: Some("medium".to_string()),
        ..with_issues
    };
    assert_eq!(
        build_commit_message(
            "feat(core): x",
            "Work-Item",
            "A-1",
            Some(&with_both_thinking),
            None,
            None
        ),
        "feat(core): x\n\nWork-Item: A-1\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 2\nReview-Issues: bug,tests\nImpl-Thinking: high\nReviewer-Thinking: medium\n"
    );
    let with_impl_only = ReviewTrailers {
        impl_thinking: Some("low".to_string()),
        ..review
    };
    assert_eq!(
        build_commit_message(
            "feat(core): x",
            "Work-Item",
            "A-1",
            Some(&with_impl_only),
            None,
            None
        ),
        "feat(core): x\n\nWork-Item: A-1\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 2\nImpl-Thinking: low\n"
    );
}

#[test]
fn requested_attribution_is_written_only_without_a_receipt() {
    let build = |review: Option<&ReviewTrailers>, model, thinking| {
        build_commit_message("feat(core): x", "Work-Item", "A-1", review, model, thinking)
    };
    assert_eq!(
        build(None, Some("gemini-4-neon"), None),
        "feat(core): x\n\nWork-Item: A-1\nImpl-Model: gemini-4-neon\n"
    );
    assert_eq!(
        build(None, Some("gemini-4-neon"), Some("high")),
        "feat(core): x\n\nWork-Item: A-1\nImpl-Model: gemini-4-neon\nImpl-Thinking: high\n"
    );
    let receipt = ReviewTrailers {
        impl_model: "claude-opus".to_string(),
        reviewer_model: "gpt-5".to_string(),
        review_rounds: 1,
        review_issues: Vec::new(),
        impl_thinking: None,
        reviewer_thinking: None,
    };
    assert_eq!(
        build(Some(&receipt), Some("gemini-4-neon"), Some("high")),
        "feat(core): x\n\nWork-Item: A-1\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 1\n"
    );
}

const OLD: &str = "1111111";
const TREE: &str = "2222222";

fn verify(log: &str) -> std::result::Result<(), String> {
    verify_delivery_commit(log, "Work-Item", "FEAT-1", OLD, TREE, None)
}

#[test]
fn the_delivery_commit_must_have_the_old_head_the_expected_tree_and_exactly_the_trailer() {
    assert_eq!(verify(&format!("abc123\n{OLD}\n{TREE}\nFEAT-1\n")), Ok(()));
    // One violated condition per case: the message names it.
    for (log, expected) in [
        (
            format!("abc123\n{OLD} 9999999\n{TREE}\nFEAT-1\n"),
            "parents",
        ),
        (format!("abc123\n9999999\n{TREE}\nFEAT-1\n"), "parents"),
        (format!("abc123\n\n{TREE}\nFEAT-1\n"), "parents"),
        (format!("abc123\n{OLD}\n8888888\nFEAT-1\n"), "8888888"),
        (format!("abc123\n{OLD}\n{TREE}\n"), "trailers []"),
        (format!("abc123\n{OLD}\n{TREE}\nFEAT-2\n"), "[\"FEAT-2\"]"),
        (
            format!("abc123\n{OLD}\n{TREE}\nFEAT-1\nFEAT-2\n"),
            "[\"FEAT-1\", \"FEAT-2\"]",
        ),
    ] {
        match verify(&log) {
            Err(problem) => assert!(
                problem.contains("abc123") && problem.contains(expected),
                "{log:?}: `{problem}` should mention `{expected}`"
            ),
            Ok(()) => panic!("{log:?} must be rejected"),
        }
    }
    // A wrong tree wins over a wrong trailer: the content is what the review judged.
    let both = verify(&format!("abc123\n{OLD}\n8888888\nFEAT-2\n"));
    assert!(both.is_err_and(|p| p.contains("tree")));
}

#[test]
fn a_status_lists_at_most_three_paths() {
    assert_eq!(list_status_paths(" M a.rs\n"), "a.rs");
    assert_eq!(list_status_paths(" M a\n?? b\nA  c\n"), "a, b, c");
    assert_eq!(
        list_status_paths(" M a\n?? b\nA  c\n M d\n M e\n"),
        "a, b, c and 2 more"
    );
    assert_eq!(list_paths([]), "");
}

#[test]
fn the_index_listing_separates_unmerged_from_hidden_entries() {
    let listing =
        "H a.rs\0M conflict.rs\0h assumed.rs\0S sparse.rs\0s both.rs\0H dir/b c.rs\0C changed.rs\0";
    assert_eq!(
        index_problems(listing),
        IndexProblems {
            unmerged: vec!["conflict.rs".to_string()],
            hidden: vec![
                "assumed.rs".to_string(),
                "sparse.rs".to_string(),
                "both.rs".to_string()
            ],
        }
    );
    assert_eq!(index_problems("H a\0H b\0C c\0"), IndexProblems::default());
    assert_eq!(index_problems(""), IndexProblems::default());
}

#[test]
fn only_gitlink_entries_of_the_raw_diff_are_submodule_changes() {
    let raw = ":160000 160000 aaaa 0000 M\0sub\0:100644 100644 aaaa 0000 M\0docs/x.md\0:100644 160000 aaaa 0000 T\0dir/mod\0";
    assert_eq!(submodule_changes(raw), ["sub", "dir/mod"]);
    assert_eq!(
        submodule_changes(":100644 100644 a 0 M\0x.md\0"),
        Vec::<String>::new()
    );
    assert_eq!(submodule_changes(""), Vec::<String>::new());
}

#[test]
fn a_waiver_reason_is_one_non_empty_line_without_control_characters() {
    for ok in [
        "data only, no new logic",
        "  padded  ",
        "règle: données seules — pas de logique",
        "a: b: c",
    ] {
        assert_eq!(check_waiver_reason(ok), Ok(()), "{ok:?}");
    }
    for (bad, expected) in [
        ("", "empty"),
        (" \t ", "empty"),
        ("one\ntwo", "control"),
        ("one\r\ntwo", "control"),
        ("tab\there", "control"),
        ("bell\u{7}", "control"),
        ("esc\u{1b}[0m", "control"),
        ("nul\0", "control"),
    ] {
        match check_waiver_reason(bad) {
            Err(problem) => assert!(
                problem.contains(expected),
                "{bad:?}: `{problem}` should mention `{expected}`"
            ),
            Ok(()) => panic!("{bad:?} must be rejected"),
        }
    }
}

#[test]
fn the_waiver_trailer_closes_the_trailer_paragraph_after_the_attribution() {
    let build = |review: Option<&ReviewTrailers>, model, thinking| {
        with_waiver(
            build_commit_message("feat(core): x", "Work-Item", "A-1", review, model, thinking),
            Some("data only"),
        )
    };
    assert_eq!(
        build(None, None, None),
        "feat(core): x\n\nWork-Item: A-1\nReview-Waived: data only\n"
    );
    assert_eq!(
        build(None, Some("gemini-4-neon"), Some("high")),
        "feat(core): x\n\nWork-Item: A-1\nImpl-Model: gemini-4-neon\nImpl-Thinking: high\nReview-Waived: data only\n"
    );
    assert_eq!(
        with_waiver("m\n\nWork-Item: A-1\n".to_string(), None),
        "m\n\nWork-Item: A-1\n"
    );
}

#[test]
fn a_waived_delivery_commit_carries_exactly_the_requested_waiver() {
    let verify_waived = |log: &str, waived: Option<&str>| {
        verify_delivery_commit(log, "Work-Item", "FEAT-1", OLD, TREE, waived)
    };
    let head = format!("abc123\n{OLD}\n{TREE}\nFEAT-1\n");
    assert_eq!(
        verify_waived(&format!("{head}\0data only\n"), Some("data only")),
        Ok(())
    );
    assert_eq!(verify_waived(&format!("{head}\0\n"), None), Ok(()));
    assert_eq!(verify_waived(&head, None), Ok(()));
    for (log, waived) in [
        // A hook or setting dropped or rewrote the trailer.
        (format!("{head}\0\n"), Some("data only")),
        (format!("{head}\0other\n"), Some("data only")),
        // A waiver nobody asked for, or a second one.
        (format!("{head}\0data only\n"), None),
        (format!("{head}\0data only\ndata only\n"), Some("data only")),
    ] {
        match verify_waived(&log, waived) {
            Err(problem) => assert!(
                problem.contains("Review-Waived") && problem.contains("abc123"),
                "{log:?}: `{problem}`"
            ),
            Ok(()) => panic!("{log:?} / {waived:?} must be rejected"),
        }
    }
}

#[test]
fn a_fast_forward_is_a_plain_refusal_only_when_head_and_the_index_are_as_before() {
    use super::catchup::{Outcome, outcome};
    // (git succeeded, HEAD, index unchanged) with from `a` and the pinned base `b`.
    let cases = [
        (true, "b", true, Outcome::Applied),
        (true, "b", false, Outcome::Applied),
        (false, "a", true, Outcome::Refused),
        // Git wrote the index and the files, then could not move HEAD (a ref lock).
        (false, "a", false, Outcome::Failed),
        // Exit 0 without the pinned base: nothing proves it.
        (true, "a", true, Outcome::Failed),
        (true, "c", true, Outcome::Failed),
        (false, "b", true, Outcome::Failed),
        (false, "c", true, Outcome::Failed),
    ];
    for (success, head, index_unchanged, expected) in cases {
        assert_eq!(
            outcome(success, head, "a", "b", index_unchanged),
            expected,
            "success {success}, HEAD {head}, index unchanged {index_unchanged}"
        );
    }
}

#[test]
fn a_raw_listing_is_decoded_strictly_and_malformed_entries_are_git_errors() {
    use super::catchup::raw_entries;
    let meta = ":100644 100644 aaaa bbbb M";
    let good = format!("{meta}\0a b.rs\0{meta}\0dir/z.rs\0");
    assert_eq!(raw_entries(good.as_bytes()).map(|e| e.len()).ok(), Some(2));
    assert_eq!(raw_entries(b"").map(|e| e.len()).ok(), Some(0));

    // A path that is not UTF-8 is refused, never inspected under a substituted name.
    let mut bad = format!("{meta}\0").into_bytes();
    bad.extend_from_slice(b"bad\xff.rs\0");
    let refused = raw_entries(&bad).err();
    assert_eq!(
        refused.as_ref().map(|f| f.reason),
        Some(FailureReason::CatchUpRefused)
    );
    assert!(
        refused.is_some_and(|f| f.message.contains("bad")),
        "the path is named"
    );

    // A truncated listing is a Git error, never silently accepted.
    for truncated in [&b":100644 100644 aaaa bbbb M\0"[..], b":100644 M\0x\0"] {
        assert_eq!(
            raw_entries(truncated).err().map(|f| f.reason),
            Some(FailureReason::GitError)
        );
    }
}
