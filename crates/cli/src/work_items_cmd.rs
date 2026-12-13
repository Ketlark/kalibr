use std::path::Path;

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Result;
use kalibr_core::git::ensure_worktree_root;
use kalibr_core::work_item::{Board, WorkItem, WorkItemState};
use serde::Serialize;

use crate::output::{Envelope, write_json, write_line};

#[derive(Debug, Serialize)]
struct ReadyData {
    items: Vec<WorkItem>,
}

fn load_board(repo: &Path) -> Result<Board> {
    // Repository identity first: a non-repo directory reports the Git error, not "run init".
    ensure_worktree_root(repo)?;
    let config = ProjectConfig::load(repo)?;
    Board::load(repo, &config)
}

/// `kalibr ready`: open items whose dependencies are all delivered.
pub fn ready(repo: &Path, json: bool) -> Result<()> {
    let board = load_board(repo)?;
    let items = board.ready();
    if json {
        let _ = write_json(&Envelope::ok(ReadyData { items }));
    } else if items.is_empty() {
        let _ = write_line("no ready work items");
    } else {
        for item in &items {
            let _ = write_line(&item_line(item));
        }
    }
    Ok(())
}

/// `kalibr board`: every open item grouped by state, plus dependency cycles.
pub fn board(repo: &Path, json: bool) -> Result<()> {
    let board = load_board(repo)?;
    if json {
        let _ = write_json(&Envelope::ok(&board));
        return Ok(());
    }
    for (state, label) in [
        (WorkItemState::Ready, "READY"),
        (WorkItemState::Blocked, "BLOCKED"),
    ] {
        let group: Vec<&WorkItem> = board.items.iter().filter(|i| i.state == state).collect();
        let _ = write_line(&format!("{label} ({})", group.len()));
        for item in group {
            let _ = write_line(&format!("  {}", item_line(item)));
        }
    }
    let _ = write_line(&format!("DELIVERED ({})", board.delivered.len()));
    for id in &board.delivered {
        let _ = write_line(&format!("  {id}"));
    }
    if !board.cycles.is_empty() {
        let _ = write_line(&format!("CYCLES ({})", board.cycles.len()));
        for cycle in &board.cycles {
            let _ = write_line(&format!("  {}", cycle.join(" <-> ")));
        }
    }
    Ok(())
}

/// `kalibr show <ID>`: header, metadata and Markdown body of one open item.
pub fn show(repo: &Path, json: bool, id: &str) -> Result<()> {
    let item = load_board(repo)?.get(id)?;
    if json {
        let _ = write_json(&Envelope::ok(&item));
        return Ok(());
    }
    let _ = write_line(&item_line(&item));
    let _ = write_line(&format!("path: {}", item.path.display()));
    let _ = write_line(&format!("lane: {}", item.meta.lane));
    if !item.meta.depends_on.is_empty() {
        let _ = write_line(&format!("depends_on: {}", item.meta.depends_on.join(", ")));
    }
    if !item.meta.source.is_empty() {
        let _ = write_line(&format!("source: {}", item.meta.source.join(", ")));
    }
    let _ = write_line("");
    let _ = write_line(item.body.trim_end());
    Ok(())
}

fn item_line(item: &WorkItem) -> String {
    let state = match item.state {
        WorkItemState::Ready => "ready",
        WorkItemState::Blocked => "blocked",
        WorkItemState::Delivered => "delivered",
    };
    let mut line = format!(
        "{} [{}/{}] {} {}",
        item.meta.id,
        priority_label(item),
        item.meta.rank,
        state,
        item.meta.title
    );
    if !item.unmet_dependencies.is_empty() {
        line.push_str(&format!(
            " (waiting on: {})",
            item.unmet_dependencies.join(", ")
        ));
    }
    line
}

fn priority_label(item: &WorkItem) -> String {
    serde_json::to_value(item.meta.priority)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}
