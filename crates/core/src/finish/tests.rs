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
        (R::GateNotConfigured, "gate_not_configured"),
        (R::WorkItemUnavailable, "work_item_unavailable"),
        (R::HeadUnavailable, "head_unavailable"),
        (R::BaseNotLocalBranch, "base_not_local_branch"),
        (R::OnBaseBranch, "on_base_branch"),
        (R::OperationInProgress, "operation_in_progress"),
        (R::DirtyWorkingTree, "dirty_working_tree"),
        (R::BehindBase, "behind_base"),
        (R::RemoteUnavailable, "remote_unavailable"),
        (R::GateFailed, "gate_failed"),
        (R::GateError, "gate_error"),
        (R::GateSideEffects, "gate_side_effects"),
        (R::ReviewNotSatisfied, "review_not_satisfied"),
        (R::ReviewUnavailable, "review_unavailable"),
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
fn the_new_head_must_carry_exactly_the_work_item_trailer() {
    let ok = "abc123\nFEAT-1\n";
    assert_eq!(verify_trailer(ok, "Work-Item", "FEAT-1"), Ok(()));
    for (log, found) in [
        ("abc123\n", "[]"),
        ("abc123\nFEAT-2\n", "[\"FEAT-2\"]"),
        ("abc123\nFEAT-1\nFEAT-2\n", "[\"FEAT-1\", \"FEAT-2\"]"),
    ] {
        match verify_trailer(log, "Work-Item", "FEAT-1") {
            Err(problem) => assert!(
                problem.contains("abc123") && problem.contains(found),
                "{problem}"
            ),
            Ok(()) => panic!("{log:?} must be rejected"),
        }
    }
}

#[test]
fn a_dirty_status_lists_at_most_three_paths() {
    assert_eq!(list_paths(" M a.rs\n"), "a.rs");
    assert_eq!(list_paths(" M a\n?? b\nA  c\n"), "a, b, c");
    assert_eq!(
        list_paths(" M a\n?? b\nA  c\n M d\n M e\n"),
        "a, b, c and 2 more"
    );
}

#[test]
fn the_delivery_commit_may_only_remove_the_work_item() {
    let item = "docs/work-items/A.md";
    assert_eq!(
        verify_deletion_only("D\0docs/work-items/A.md\0", item),
        Ok(())
    );
    for diff in [
        "",
        "D\0docs/work-items/A.md\0M\0src/lib.rs\0",
        "M\0docs/work-items/A.md\0",
    ] {
        match verify_deletion_only(diff, item) {
            Err(problem) => assert!(problem.contains("must only remove"), "{problem}"),
            Ok(()) => panic!("{diff:?} must be rejected"),
        }
    }
}
