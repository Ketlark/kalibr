use std::path::{Component, Path};

use crate::error::Result;
use crate::git::line_reason_problem;
use crate::work_item::{Priority, RemovedPriority, WorkItemError, WorkItemMeta};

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
/// `path` is only used for error messages. A removed `priority` value is refused.
pub fn parse_work_item(path: &Path, raw: &str) -> Result<(WorkItemMeta, String)> {
    parse(path, raw, false)
}

/// Same as [`parse_work_item`] for the fiche of an already delivered item: a removed `priority`
/// value is read as `p3` and, without an `on_hold` of its own, held as
/// `historical priority <value>`.
pub fn parse_historical_work_item(path: &Path, raw: &str) -> Result<(WorkItemMeta, String)> {
    parse(path, raw, true)
}

fn parse(path: &Path, raw: &str, historical: bool) -> Result<(WorkItemMeta, String)> {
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

    let meta = frontmatter_meta(path, toml_src, historical)?;
    if meta.id.trim().is_empty() {
        return Err(invalid("`id` must not be empty").into());
    }
    if let Some(problem) = meta
        .on_hold
        .as_deref()
        .and_then(|reason| line_reason_problem("`on_hold` reason", reason))
    {
        return Err(invalid(&problem).into());
    }

    Ok((meta, body.trim_start_matches('\n').to_string()))
}

/// Typed parse of the frontmatter. Only when it fails is the frontmatter read once as a TOML
/// table, to tell a removed `priority` (refused, or normalized for a delivered item's fiche)
/// from any other frontmatter error.
fn frontmatter_meta(
    path: &Path,
    toml_src: &str,
    historical: bool,
) -> std::result::Result<WorkItemMeta, WorkItemError> {
    let invalid = |message: &str| WorkItemError::Invalid {
        path: path.to_path_buf(),
        message: format!("invalid frontmatter: {message}"),
    };
    let source = match toml::from_str::<WorkItemMeta>(toml_src) {
        Ok(meta) => return Ok(meta),
        Err(source) => source,
    };
    let Ok(mut table) = toml::from_str::<toml::Table>(toml_src) else {
        return Err(invalid(source.message()));
    };
    let Some(removed) = table
        .get("priority")
        .and_then(toml::Value::as_str)
        .and_then(RemovedPriority::from_value)
    else {
        return Err(invalid(source.message()));
    };
    if !historical {
        return Err(WorkItemError::RemovedPriority {
            path: path.to_path_buf(),
            value: removed,
        });
    }
    // A delivered item's fiche: `p3`, held as `historical priority <value>` unless it already
    // has its own `on_hold`.
    table.insert(
        "priority".to_string(),
        toml::Value::String(Priority::P3.as_str().to_string()),
    );
    if !table.contains_key("on_hold") {
        table.insert(
            "on_hold".to_string(),
            toml::Value::String(format!("historical priority {}", removed.as_str())),
        );
    }
    table
        .try_into()
        .map_err(|e: toml::de::Error| invalid(e.message()))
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
mod tests;
