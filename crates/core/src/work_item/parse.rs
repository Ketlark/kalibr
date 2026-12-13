use std::path::{Component, Path};

use crate::error::Result;
use crate::work_item::{WorkItemError, WorkItemMeta};

const FRONTMATTER_DELIMITER: &str = "+++";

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
    match lines.next() {
        Some(first) if first.trim_end() == FRONTMATTER_DELIMITER => {}
        _ => {
            return Err(invalid("missing frontmatter: file must start with a `+++` line").into());
        }
    }

    let mut toml_src = String::new();
    let mut closed = false;
    let mut body = String::new();
    for line in lines.by_ref() {
        if line.trim_end() == FRONTMATTER_DELIMITER {
            closed = true;
            break;
        }
        toml_src.push_str(line);
    }
    if !closed {
        return Err(invalid("unterminated frontmatter: missing closing `+++` line").into());
    }
    for line in lines {
        body.push_str(line);
    }

    let meta: WorkItemMeta =
        toml::from_str(&toml_src).map_err(|source| WorkItemError::Invalid {
            path: path.to_path_buf(),
            message: format!("invalid frontmatter: {}", source.message()),
        })?;
    if meta.id.trim().is_empty() {
        return Err(invalid("`id` must not be empty").into());
    }

    Ok((meta, body.trim_start_matches('\n').to_string()))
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
}
