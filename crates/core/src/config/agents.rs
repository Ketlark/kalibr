use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::{GateRunBy, ProjectConfig};
use crate::error::{Error, Result};
use crate::git::refuse_symlink_file;
use crate::markdown::{is_closing_fence, parse_opening_fence};

pub const AGENTS_FILE_NAME: &str = "AGENTS.md";
pub const AGENTS_START_MARKER: &str = "<!-- kalibr:start -->";
pub const AGENTS_END_MARKER: &str = "<!-- kalibr:end -->";

const WORKFLOW_HEAD: &str = concat!(
    "## Delivery workflow (kalibr)\n",
    "\n",
    "- Pick work with `kalibr ready`; read its spec with `kalibr show <ID>`.\n",
    "- Implement on a branch and do NOT commit.\n",
);

/// The gate rule when `[gate] run_by = "agent"` (the default).
const GATE_LINE_AGENT: &str = "- Run `kalibr gate` until it passes.\n";

/// The gate rule when `[gate] run_by = "host"`.
const GATE_LINE_HOST: &str = "- Do NOT run `kalibr gate`: the host runs the gate once, in `kalibr finish`. Run only the checks your repository's instructions name for your change.\n";

const WORKFLOW_TAIL: &str = concat!(
    "- Review: ask `kalibr review status`; only `not_required` and `approved` let `finish` proceed. Waiving a required review (`finish --waive-review`) is the host's decision, never the agent's.\n",
    "- Any other status: `required` / `stale`: get the review the policy asks for and record it with `kalibr review record`. `blocked`: a `fix_before_merge` verdict means fix, then the changed diff needs a new review; a `block` verdict means stop and hand back to the host. `same_family_violation` / `unknown_family` / `ambiguous_family`: the implementer, the reviewer or the `[review.families]` table may be at fault; follow the status message or hand back to the host.\n",
    "- Delivery is done by the host with `kalibr finish <ID> -m \"<conventional commit>\"` (one commit; never commit or merge by hand).",
);

/// The one normative agent workflow text; only its gate rule depends on `[gate] run_by`. The
/// binary serves it everywhere: `config --json` (`data.workflow`), MCP `initialize`
/// `instructions` and the `init --agents` section; adapters read it from there and keep no copy.
pub fn workflow_text(run_by: GateRunBy) -> String {
    let gate_line = match run_by {
        GateRunBy::Agent => GATE_LINE_AGENT,
        GateRunBy::Host => GATE_LINE_HOST,
    };
    format!("{WORKFLOW_HEAD}{gate_line}{WORKFLOW_TAIL}")
}

/// Marker-delimited agent workflow block written by `kalibr init --agents`.
pub fn kalibr_agents_section(run_by: GateRunBy) -> String {
    let workflow = workflow_text(run_by);
    format!("{AGENTS_START_MARKER}\n{workflow}\n{AGENTS_END_MARKER}")
}

struct MarkerSpan {
    start: usize,
    end: usize,
}

fn find_standalone_markers(path: &Path, text: &str) -> Result<(Vec<MarkerSpan>, Vec<MarkerSpan>)> {
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    let mut open_fence: Option<(u8, usize)> = None;
    let mut offset = 0usize;

    for raw_line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let without_lf = raw_line.strip_suffix('\n').unwrap_or(raw_line);
        let content = without_lf.strip_suffix('\r').unwrap_or(without_lf);
        let content_end = line_start + content.len();

        if let Some((ch, open_len)) = open_fence {
            if is_closing_fence(content, ch, open_len) {
                open_fence = None;
            }
            continue;
        }
        if let Some(fence) = parse_opening_fence(content) {
            open_fence = Some(fence);
            continue;
        }

        // Only match markers at column 0 (no leading whitespace; trailing spaces/tabs allowed).
        let trimmed_end = content.trim_end_matches([' ', '\t']);
        if trimmed_end == AGENTS_START_MARKER {
            starts.push(MarkerSpan {
                start: line_start,
                end: content_end,
            });
        } else if trimmed_end == AGENTS_END_MARKER {
            ends.push(MarkerSpan {
                start: line_start,
                end: content_end,
            });
        }
    }

    if open_fence.is_some() {
        return Err(Error::InvalidConfig {
            path: path.to_path_buf(),
            message: "unclosed fenced code block in AGENTS.md".to_string(),
        });
    }

    Ok((starts, ends))
}

/// Pure transformation for `AGENTS.md`: inserts or replaces the standalone marker-delimited
/// kalibr section outside fenced code blocks without touching any bytes outside the markers,
/// preserving CRLF line endings when present.
pub fn render_agents_md(path: &Path, existing: Option<&str>, run_by: GateRunBy) -> Result<String> {
    let base_section = kalibr_agents_section(run_by);
    let base_section = base_section.as_str();
    let Some(text) = existing else {
        return Ok(format!("{base_section}\n"));
    };

    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let section = if eol == "\r\n" {
        base_section.replace('\n', "\r\n")
    } else {
        base_section.to_owned()
    };

    let (starts, ends) = find_standalone_markers(path, text)?;
    match (starts.as_slice(), ends.as_slice()) {
        ([], []) => {
            if text.is_empty() {
                Ok(format!("{section}{eol}"))
            } else if text.ends_with("\r\n\r\n") || text.ends_with("\n\n") {
                Ok(format!("{text}{section}{eol}"))
            } else if text.ends_with("\r\n") || text.ends_with('\n') {
                Ok(format!("{text}{eol}{section}{eol}"))
            } else {
                Ok(format!("{text}{eol}{eol}{section}{eol}"))
            }
        }
        ([start], [end]) if end.start > start.end => {
            let mut out = String::with_capacity(text.len() + section.len());
            out.push_str(&text[..start.start]);
            out.push_str(&section);
            out.push_str(&text[end.end..]);
            Ok(out)
        }
        _ => Err(Error::InvalidConfig {
            path: path.to_path_buf(),
            message: format!(
                "malformed kalibr markers in AGENTS.md (expected `{AGENTS_START_MARKER}` before `{AGENTS_END_MARKER}`)"
            ),
        }),
    }
}

/// Create or idempotently update `AGENTS.md` in `repo_root` with the kalibr workflow section for
/// the repository's `[gate] run_by` (the default when it has no `.delivery.toml` yet; an invalid
/// one is an error).
pub fn upsert_agents_md(repo_root: &Path) -> Result<PathBuf> {
    let path = repo_root.join(AGENTS_FILE_NAME);
    refuse_symlink_file(&path)?;
    let run_by = match ProjectConfig::load(repo_root) {
        Ok(config) => config.gate_run_by(),
        Err(Error::ConfigNotFound { .. }) => GateRunBy::default(),
        Err(err) => return Err(err),
    };
    let existing = match fs::read_to_string(&path) {
        Ok(content) => Some(content),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(source) => return Err(Error::ReadFile { path, source }),
    };
    let rendered = render_agents_md(&path, existing.as_deref(), run_by)?;
    fs::write(&path, rendered).map_err(|source| Error::WriteFile {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}
