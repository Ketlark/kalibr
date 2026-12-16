use super::*;

#[test]
fn parses_delivery_commits_from_nul_delimited_git_log() {
    assert!(parse_delivery_commits(b"").is_empty());

    let raw = concat!(
        "\01111111111111111111111111111111111111111\0\0\nD\0docs/work-items/A.md\0M\0src/my\x1efile.rs\0",
        "\02222222222222222222222222222222222222222\0  X-1\x1fA \n\n X-2 \0",
        "\03333333333333333333333333333333333333333\0A-1\0\nA\0docs/work-items/B.md\0M\0dir/line1\nline2\0",
    );
    assert_eq!(
        parse_delivery_commits(raw.as_bytes()),
        vec![
            DeliveryCommit {
                oid: "1111111111111111111111111111111111111111".to_string(),
                trailers: vec![],
                deleted_paths: vec!["docs/work-items/A.md".to_string()],
                changed_paths: vec![
                    "docs/work-items/A.md".to_string(),
                    "src/my\x1efile.rs".to_string(),
                ],
            },
            DeliveryCommit {
                oid: "2222222222222222222222222222222222222222".to_string(),
                trailers: vec!["X-1\x1fA".to_string(), "X-2".to_string()],
                deleted_paths: vec![],
                changed_paths: vec![],
            },
            DeliveryCommit {
                oid: "3333333333333333333333333333333333333333".to_string(),
                trailers: vec!["A-1".to_string()],
                deleted_paths: vec![],
                changed_paths: vec![
                    "docs/work-items/B.md".to_string(),
                    "dir/line1\nline2".to_string(),
                ],
            },
        ]
    );
}

#[test]
fn parses_delivery_log_with_review_trailers_and_numstat_including_binary() {
    assert!(parse_delivery_log(b"").is_empty());

    let raw = concat!(
        "\01111111111111111111111111111111111111111\01700000100\0CORE-1\x1fx\n CORE-9 \0claude-opus\0gpt-5\02\0tests, bug , tests\0high\0medium\0\0",
        // Control bytes in a path (`0x1e`, `0x1f`) stay inside the numstat item.
        "\n12\t3\tsrc/li\x1eb\x1f.rs\0-\t-\tassets/logo.png\00\t15\tdocs/work-items/CORE-1.md\0",
        "\02222222222222222222222222222222222222222\01700000200\0CORE-2\0\0\0\0\0\0\0\0",
        "\n5\t0\ttests/a.rs\0",
        // Invalid rounds (0 or non-numeric) becomes None; empty diff stays empty.
        "\03333333333333333333333333333333333333333\01700000300\0CORE-3\0m1\0m2\00\0scope\nspec_drift\0low\0\0data only: manual\0",
    );
    assert_eq!(
        parse_delivery_log(raw.as_bytes()),
        vec![
            DeliveryLogEntry {
                oid: "1111111111111111111111111111111111111111".to_string(),
                committed_at_unix: 1_700_000_100,
                work_items: vec!["CORE-1\x1fx".to_string(), "CORE-9".to_string()],
                impl_model: Some("claude-opus".to_string()),
                impl_thinking: Some("high".to_string()),
                reviewer_model: Some("gpt-5".to_string()),
                reviewer_thinking: Some("medium".to_string()),
                review_rounds: Some(2),
                review_issues: vec!["bug".to_string(), "tests".to_string()],
                review_waived: None,
                numstat: vec![
                    NumstatEntry {
                        added: 12,
                        deleted: 3,
                        path: "src/li\x1eb\x1f.rs".to_string(),
                    },
                    NumstatEntry {
                        added: 0,
                        deleted: 0,
                        path: "assets/logo.png".to_string(),
                    },
                    NumstatEntry {
                        added: 0,
                        deleted: 15,
                        path: "docs/work-items/CORE-1.md".to_string(),
                    },
                ],
            },
            DeliveryLogEntry {
                oid: "2222222222222222222222222222222222222222".to_string(),
                committed_at_unix: 1_700_000_200,
                work_items: vec!["CORE-2".to_string()],
                impl_model: None,
                impl_thinking: None,
                reviewer_model: None,
                reviewer_thinking: None,
                review_rounds: None,
                review_issues: vec![],
                review_waived: None,
                numstat: vec![NumstatEntry {
                    added: 5,
                    deleted: 0,
                    path: "tests/a.rs".to_string(),
                }],
            },
            DeliveryLogEntry {
                oid: "3333333333333333333333333333333333333333".to_string(),
                committed_at_unix: 1_700_000_300,
                work_items: vec!["CORE-3".to_string()],
                impl_model: Some("m1".to_string()),
                impl_thinking: Some("low".to_string()),
                reviewer_model: Some("m2".to_string()),
                reviewer_thinking: None,
                review_rounds: None,
                review_issues: vec!["scope".to_string(), "spec_drift".to_string()],
                review_waived: Some("data only: manual".to_string()),
                numstat: vec![],
            },
        ]
    );
}

#[test]
fn parses_commit_log_with_multiline_messages_numstat_and_empty_commits() {
    assert!(parse_commit_log(b"").is_empty());

    let raw = concat!(
        // Real framing: `%B` ends with a newline, then the `-z` terminator; control bytes in the
        // message or a path stay inside their field.
        "\01111111111111111111111111111111111111111\01700000100\0feat: a\x1e\n\nbody\x1f\n\nThis reverts commit abc.\n\0\n3\t1\tsrc/a b\x1e.rs\0-\t-\tlogo.png\0",
        "\02222222222222222222222222222222222222222\01700000200\0chore: empty\n\0",
        // Unparseable timestamp: record skipped.
        "\03333333333333333333333333333333333333333\0nope\0fix: x\n\0",
    );
    assert_eq!(
        parse_commit_log(raw.as_bytes()),
        vec![
            CommitLogEntry {
                oid: "1111111111111111111111111111111111111111".to_string(),
                committed_at_unix: 1_700_000_100,
                message: "feat: a\x1e\n\nbody\x1f\n\nThis reverts commit abc.\n".to_string(),
                numstat: vec![
                    NumstatEntry {
                        added: 3,
                        deleted: 1,
                        path: "src/a b\x1e.rs".to_string(),
                    },
                    NumstatEntry {
                        added: 0,
                        deleted: 0,
                        path: "logo.png".to_string(),
                    },
                ],
            },
            CommitLogEntry {
                oid: "2222222222222222222222222222222222222222".to_string(),
                committed_at_unix: 1_700_000_200,
                message: "chore: empty\n".to_string(),
                numstat: vec![],
            },
        ]
    );
}

#[test]
fn parses_cat_file_batch_blobs_missing_and_non_blobs() {
    assert!(parse_cat_file_batch(b"").is_empty());

    let raw = concat!(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa blob 5\nhello\n",
        "1111^:docs/work-items/NOPE.md missing\n",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb tree 4\ntree\n",
        "cccccccccccccccccccccccccccccccccccccccc blob 3\na\nb\n",
    );
    assert_eq!(
        parse_cat_file_batch(raw.as_bytes()),
        vec![Some(b"hello".to_vec()), None, None, Some(b"a\nb".to_vec()),]
    );
}
