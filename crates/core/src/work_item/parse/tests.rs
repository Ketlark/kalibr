use std::path::PathBuf;

use super::*;
use crate::error::Error;
use crate::work_item::Priority;

#[test]
fn portable_path_uses_forward_slashes() {
    let path: PathBuf = ["docs", "work-items", "A.md"].iter().collect();
    assert_eq!(portable_path(&path), "docs/work-items/A.md");
    assert_eq!(portable_path(Path::new("A.md")), "A.md");
}

const VALID: &str = "+++\nid = \"A-1\"\ntitle = \"First\"\npriority = \"p1\"\nrank = 7\ndepends_on = [\"B\"]\n+++\n\nBody text\nmore\n";

fn path() -> PathBuf {
    PathBuf::from("docs/work-items/A-1.md")
}

#[test]
fn parses_valid_item() {
    let Ok((meta, body)) = parse_work_item(&path(), VALID) else {
        panic!("expected valid parse");
    };
    assert_eq!(meta.id, "A-1");
    assert_eq!(meta.title, "First");
    assert_eq!(meta.priority, Priority::P1);
    assert_eq!(meta.rank, 7);
    assert_eq!(meta.lane, "feature");
    assert_eq!(meta.depends_on, vec!["B".to_string()]);
    assert_eq!(body, "Body text\nmore\n");
}

#[test]
fn tolerates_crlf_and_bom() {
    let raw = format!("\u{feff}{}", VALID.replace('\n', "\r\n"));
    let Ok((meta, body)) = parse_work_item(&path(), &raw) else {
        panic!("expected valid parse");
    };
    assert_eq!(meta.id, "A-1");
    assert_eq!(body, "Body text\nmore\n");
}

#[test]
fn rejects_missing_frontmatter() {
    let err = parse_work_item(&path(), "# just markdown\n");
    assert!(matches!(
        err,
        Err(Error::WorkItem(WorkItemError::Invalid { ref message, .. })) if message.contains("missing frontmatter")
    ));
    let preamble = parse_work_item(
        &path(),
        "preamble\nid = \"A-1\"\ntitle = \"First\"\npriority = \"p0\"\n+++\nbody\n",
    );
    assert!(matches!(
        preamble,
        Err(Error::WorkItem(WorkItemError::Invalid { ref message, .. })) if message.contains("missing frontmatter")
    ));
}

#[test]
fn rejects_unterminated_frontmatter() {
    let err = parse_work_item(&path(), "+++\nid = \"A-1\"\n");
    assert!(matches!(
        err,
        Err(Error::WorkItem(WorkItemError::Invalid { .. }))
    ));
}

#[test]
fn rejects_bad_toml_and_missing_fields() {
    let bad = parse_work_item(&path(), "+++\nid = = \n+++\nbody\n");
    assert!(matches!(
        bad,
        Err(Error::WorkItem(WorkItemError::Invalid { .. }))
    ));
    let missing = parse_work_item(&path(), "+++\nid = \"A-1\"\n+++\nbody\n");
    assert!(matches!(
        missing,
        Err(Error::WorkItem(WorkItemError::Invalid { .. }))
    ));
}

#[test]
fn parse_work_item_round_trips_and_tolerates_adversarial_inputs() {
    let priorities = [Priority::P0, Priority::P1, Priority::P2, Priority::P3];
    let special_strings = [
        "plain",
        "🦀 unicode café",
        "line1\nline2",
        "line1\n+++\nline2",
        "quotes \"and\" \\backslashes\\",
        "\u{feff}bom-inside",
    ];
    let bodies = [
        "",
        "\n\nBody\n",
        "Body with +++\nline2",
        "Body with\n+++\nline2",
        "🦀\r\ntail",
    ];

    for (idx, &priority) in priorities.iter().enumerate() {
        for special in special_strings {
            for body in bodies {
                let meta = WorkItemMeta {
                    id: format!("ITEM-{idx}"),
                    title: special.to_string(),
                    priority,
                    on_hold: (idx % 2 == 0).then(|| "owner decision: café 🦀".to_string()),
                    rank: if idx % 2 == 0 { 0 } else { u32::MAX },
                    lane: special.to_string(),
                    depends_on: if idx == 0 {
                        Vec::new()
                    } else {
                        vec!["DEP-1".to_string(), special.to_string()]
                    },
                    source: vec![special.to_string()],
                    paths: (idx % 2 == 1).then(|| vec![special.to_string()]),
                };
                let Ok(toml_src) = toml::to_string(&meta) else {
                    panic!("expected WorkItemMeta to serialize");
                };
                let doc = format!("+++\n{toml_src}+++\n{body}");
                let Ok((parsed_meta, parsed_body)) = parse_work_item(&path(), &doc) else {
                    panic!("expected round-trip parse to succeed for {doc:?}");
                };
                assert_eq!(parsed_meta, meta);
                let expected_body = body.replace("\r\n", "\n");
                assert_eq!(parsed_body, expected_body.trim_start_matches('\n'));

                // LF documents with BOM + CRLF must produce the exact same result.
                if !body.contains('\r') {
                    let bom_crlf = format!("\u{feff}{}", doc.replace('\n', "\r\n"));
                    let Ok((m2, b2)) = parse_work_item(&path(), &bom_crlf) else {
                        panic!("expected BOM+CRLF parse to succeed");
                    };
                    assert_eq!(m2, parsed_meta);
                    assert_eq!(b2, parsed_body);
                }
            }
        }
    }

    // Reject whitespace-only `id` and malformed token combinations with specific errors.
    let blank_id = parse_work_item(
        &path(),
        "+++\nid = \"  \t \"\ntitle = \"T\"\npriority = \"p0\"\n+++\n",
    );
    assert!(matches!(
        blank_id,
        Err(Error::WorkItem(WorkItemError::Invalid { ref message, .. })) if message.contains("`id` must not be empty")
    ));
    for (malformed, expected_msg) in [
        ("", "missing frontmatter"),
        ("\u{feff}", "missing frontmatter"),
        (
            "\u{feff}\u{feff}+++\nid = \"A\"\ntitle = \"T\"\npriority = \"p0\"\n+++\n",
            "missing frontmatter",
        ),
        ("+++\r", "unterminated frontmatter"),
        ("+++\r\n+++\r\n", "invalid frontmatter"),
        ("\0\r\n+++\n\0", "missing frontmatter"),
    ] {
        let err = parse_work_item(&path(), malformed);
        assert!(
            matches!(
                err,
                Err(Error::WorkItem(WorkItemError::Invalid { ref message, .. }))
                    if message.contains(expected_msg)
            ),
            "unexpected result for {malformed:?}: {err:?}"
        );
    }
}

fn on_hold_doc(on_hold_line: &str) -> String {
    format!("+++\nid = \"A\"\ntitle = \"T\"\npriority = \"p0\"\n{on_hold_line}+++\nBody\n")
}

#[test]
fn on_hold_is_the_reason_when_present_and_none_when_absent() {
    let Ok((held, _)) = parse_work_item(
        &path(),
        &on_hold_doc("on_hold = \"waiting for the owner: GO / NO-GO\"\n"),
    ) else {
        panic!("expected a held item to parse");
    };
    assert_eq!(held.priority, Priority::P0);
    assert_eq!(
        held.on_hold.as_deref(),
        Some("waiting for the owner: GO / NO-GO")
    );
    let Ok((free, _)) = parse_work_item(&path(), &on_hold_doc("")) else {
        panic!("expected an item without on_hold to parse");
    };
    assert_eq!(free.on_hold, None);
}

#[test]
fn a_blank_multiline_or_control_character_on_hold_reason_is_refused() {
    for (reason, expected) in [
        ("\"\"", "empty"),
        ("\"  \"", "empty"),
        ("\"one\\ntwo\"", "control"),
        ("\"one\\r\\ntwo\"", "control"),
        ("\"tab\\there\"", "control"),
        ("\"bell\\u0007\"", "control"),
        ("\"nul\\u0000\"", "control"),
    ] {
        let err = parse_work_item(&path(), &on_hold_doc(&format!("on_hold = {reason}\n")));
        assert!(
            matches!(
                err,
                Err(Error::WorkItem(WorkItemError::Invalid { ref message, .. }))
                    if message.contains("`on_hold`") && message.contains(expected)
            ),
            "{reason}: {err:?}"
        );
    }
}

#[test]
fn priority_later_is_refused_with_the_p3_and_on_hold_hint() {
    let doc = "+++\nid = \"A\"\ntitle = \"T\"\npriority = \"later\"\n+++\nBody\n";
    let err = parse_work_item(&path(), doc);
    assert!(
        matches!(
            err,
            Err(Error::WorkItem(WorkItemError::RemovedPriority { ref path, value: RemovedPriority::Later }))
                if *path == self::path()
        ),
        "{err:?}"
    );
    let text = match err {
        Err(err) => err.to_string(),
        Ok(_) => panic!("expected `later` to be refused"),
    };
    assert!(
        text.contains("`later` was removed in 0.3.0: use `p3`, and `on_hold = \"<reason>\"`"),
        "{text}"
    );
}

#[test]
fn priority_waiting_is_refused_with_its_own_error() {
    let doc = "+++\nid = \"A\"\ntitle = \"T\"\npriority = \"waiting\"\n+++\nBody\n";
    let err = parse_work_item(&path(), doc);
    assert!(
        matches!(
            err,
            Err(Error::WorkItem(WorkItemError::RemovedPriority { ref path, value: RemovedPriority::Waiting }))
                if *path == self::path()
        ),
        "{err:?}"
    );
    let text = match err {
        Err(err) => err.to_string(),
        Ok(_) => panic!("expected `waiting` to be refused"),
    };
    assert!(
        text.contains("`priority = \"waiting\"`")
            && text.contains("real priority")
            && text.contains("`on_hold = \"<reason>\"`"),
        "{text}"
    );
    // Any other unknown priority keeps the generic frontmatter error.
    let other = parse_work_item(&path(), &doc.replace("waiting", "urgent"));
    assert!(matches!(
        other,
        Err(Error::WorkItem(WorkItemError::Invalid { ref message, .. }))
            if message.contains("invalid frontmatter")
    ));
}

#[test]
fn parses_multiline_toml_string_containing_delimiter_line() {
    let doc = "+++\nid = \"A\"\ntitle = \"\"\"\nline1\n+++\nline2\"\"\"\npriority = \"p0\"\n+++\n";
    let Ok((meta, body)) = parse_work_item(&path(), doc) else {
        panic!("expected counterexample with +++ inside multiline string to parse");
    };
    assert_eq!(meta.id, "A");
    assert_eq!(meta.title, "line1\n+++\nline2");
    assert_eq!(meta.priority, Priority::P0);
    assert_eq!(body, "");

    let Ok(toml_src) = toml::to_string(&meta) else {
        panic!("expected WorkItemMeta to serialize");
    };
    let round_trip_doc = format!("+++\n{toml_src}+++\n");
    let Ok((round_trip_meta, round_trip_body)) = parse_work_item(&path(), &round_trip_doc) else {
        panic!("expected round-trip counterexample to parse: {round_trip_doc:?}");
    };
    assert_eq!(round_trip_meta, meta);
    assert_eq!(round_trip_body, "");
}

#[test]
fn handles_literal_multiline_strings_body_delimiters_and_malformed_frontmatter() {
    // Literal multiline string (`'''`) containing `+++`, plus a `+++` line in the body.
    let literal_doc = "+++\nid = \"A\"\ntitle = '''\nline1\n+++\nline2'''\npriority = \"p0\"\n+++\n\nBody\n+++\nTail\n";
    let Ok((meta, body)) = parse_work_item(&path(), literal_doc) else {
        panic!("expected literal multiline string with +++ to parse");
    };
    assert_eq!(meta.title, "line1\n+++\nline2");
    assert_eq!(body, "Body\n+++\nTail\n");

    // Valid TOML syntax with `+++` in multiline string but missing required `priority`
    // reports the missing field rather than splitting on the inner `+++`.
    let missing_field = parse_work_item(
        &path(),
        "+++\nid = \"A\"\ntitle = \"\"\"\nline1\n+++\nline2\"\"\"\n+++\n",
    );
    assert!(matches!(
        missing_field,
        Err(Error::WorkItem(WorkItemError::Invalid { ref message, .. }))
            if message.contains("invalid frontmatter") && message.contains("priority")
    ));

    // Genuinely malformed TOML with `+++` in the body keeps the original error behavior.
    let malformed_with_body_delim = parse_work_item(&path(), "+++\nid = = \n+++\nBody\n+++\n");
    assert!(matches!(
        malformed_with_body_delim,
        Err(Error::WorkItem(WorkItemError::Invalid { ref message, .. }))
            if message.contains("invalid frontmatter")
    ));
}
