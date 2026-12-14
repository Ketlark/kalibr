use std::path::{Component, Path};

use crate::error::Result;
use crate::work_item::{WorkItemError, WorkItemMeta};

const FRONTMATTER_DELIMITER: &str = "+++";
const MAX_DELIMITER_CANDIDATES: usize = 64;

/// Render a relative path with `/` separators regardless of the host platform.
pub fn portable_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Why `dir` is unusable as `work_items_dir`, or `None` when it is a non-empty relative path
/// made only of normal components (no `..`, root, prefix or `.`).
pub fn work_items_dir_problem(dir: &str) -> Option<String> {
    if dir.trim().is_empty() {
        return Some("`work_items_dir` must not be empty".to_string());
    }
    let normal_only = Path::new(dir)
        .components()
        .all(|c| matches!(c, Component::Normal(_)));
    if normal_only {
        None
    } else {
        Some(format!(
            "`work_items_dir` must be a relative path inside the repository without `..`, `.`, root or prefix components, got `{dir}`"
        ))
    }
}

/// Parse `+++\n<toml>\n+++\n<body>` (tolerates CRLF line endings and a UTF-8 BOM).
/// `path` is only used for error messages.
pub fn parse_work_item(path: &Path, raw: &str) -> Result<(WorkItemMeta, String)> {
    let invalid = |message: &str| WorkItemError::Invalid {
        path: path.to_path_buf(),
        message: message.to_string(),
    };

    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let text = text.replace("\r\n", "\n");

    let mut lines = text.split_inclusive('\n');
    let first_len = match lines.next() {
        Some(first) if first.trim_end() == FRONTMATTER_DELIMITER => first.len(),
        _ => {
            return Err(invalid("missing frontmatter: file must start with a `+++` line").into());
        }
    };

    let Some((toml_src, body)) = split_frontmatter(&text[first_len..]) else {
        return Err(invalid("unterminated frontmatter: missing closing `+++` line").into());
    };

    let meta: WorkItemMeta = toml::from_str(toml_src).map_err(|source| WorkItemError::Invalid {
        path: path.to_path_buf(),
        message: format!("invalid frontmatter: {}", source.message()),
    })?;
    if meta.id.trim().is_empty() {
        return Err(invalid("`id` must not be empty").into());
    }

    Ok((meta, body.trim_start_matches('\n').to_string()))
}

fn split_frontmatter(rest: &str) -> Option<(&str, &str)> {
    let mut candidates = Vec::new();
    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        let next_offset = offset + line.len();
        if line.trim_end() == FRONTMATTER_DELIMITER {
            candidates.push((offset, next_offset));
            if candidates.len() >= MAX_DELIMITER_CANDIDATES {
                break;
            }
        }
        offset = next_offset;
    }

    let &(first_start, first_end) = candidates.first()?;
    let (start, end) = if candidates.len() == 1 {
        (first_start, first_end)
    } else {
        // Skip `+++` lines inside multiline TOML strings by taking the first candidate whose
        // preceding text is syntactically valid TOML; fall back to the first `+++` line on
        // genuinely malformed frontmatter so its error message stays unchanged.
        candidates
            .iter()
            .copied()
            .find(|&(start, _)| toml::from_str::<toml::Table>(&rest[..start]).is_ok())
            .unwrap_or((first_start, first_end))
    };

    Some((&rest[..start], &rest[end..]))
}

#[cfg(test)]
mod tests {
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
        let priorities = [
            Priority::P0,
            Priority::P1,
            Priority::P2,
            Priority::Later,
            Priority::Waiting,
        ];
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
                        rank: if idx % 2 == 0 { 0 } else { u32::MAX },
                        lane: special.to_string(),
                        depends_on: if idx == 0 {
                            Vec::new()
                        } else {
                            vec!["DEP-1".to_string(), special.to_string()]
                        },
                        source: vec![special.to_string()],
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

    #[test]
    fn parses_multiline_toml_string_containing_delimiter_line() {
        let doc =
            "+++\nid = \"A\"\ntitle = \"\"\"\nline1\n+++\nline2\"\"\"\npriority = \"p0\"\n+++\n";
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
        let Ok((round_trip_meta, round_trip_body)) = parse_work_item(&path(), &round_trip_doc)
        else {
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
}
