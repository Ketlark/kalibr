use std::path::Path;

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Result;
use kalibr_core::git::ensure_worktree_root;
use kalibr_core::work_item::{
    Board, NewWorkItemInput, Priority, WorkItem, WorkItemState, create_work_item,
};
use serde::Serialize;

use crate::output::{Envelope, write_json, write_line};

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum CliPriority {
    P0,
    P1,
    P2,
    Later,
}

impl From<CliPriority> for Priority {
    fn from(value: CliPriority) -> Self {
        match value {
            CliPriority::P0 => Self::P0,
            CliPriority::P1 => Self::P1,
            CliPriority::P2 => Self::P2,
            CliPriority::Later => Self::Later,
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct ReadyData {
    pub(crate) items: Vec<WorkItem>,
}

pub(crate) fn load_board(repo: &Path) -> Result<Board> {
    // Repository identity first: a non-repo directory reports the Git error, not "run init".
    let top_level = ensure_worktree_root(repo)?;
    let config = ProjectConfig::load(repo)?;
    Board::load_with_top_level(repo, &top_level, &config)
}

/// Open item, or the historical fiche of a delivered one (`kalibr show`, MCP `show_item`).
pub(crate) fn show_item(repo: &Path, id: &str) -> Result<WorkItem> {
    let top_level = ensure_worktree_root(repo)?;
    let config = ProjectConfig::load(repo)?;
    let board = Board::load_with_top_level(repo, &top_level, &config)?;
    board.show(repo, &config, id)
}

/// `kalibr new <ID> --title <t> ...`: scaffold a new work item and print it.
pub fn new_item(repo: &Path, json: bool, input: NewWorkItemInput) -> Result<()> {
    let item = create_work_item(repo, input)?;
    if json {
        write_json(&Envelope::ok(&item));
        return Ok(());
    }
    write_line(&format!("created {}", item.path.display()));
    write_line(&item_line(&item));
    Ok(())
}

/// `kalibr ready`: actionable (`p0`/`p1`/`p2`), unheld open items whose dependencies are all
/// delivered.
pub fn ready(repo: &Path, json: bool) -> Result<()> {
    let board = load_board(repo)?;
    let items = board.ready();
    if json {
        write_json(&Envelope::ok(ReadyData { items }));
    } else if items.is_empty() {
        write_line("no ready work items");
    } else {
        for item in &items {
            write_line(&item_line(item));
        }
    }
    Ok(())
}

/// `kalibr board`: every open item grouped as ready, deferred (`later`), on hold (`on_hold`) or
/// blocked (dependencies unmet), plus delivered IDs and dependency cycles.
pub fn board(repo: &Path, json: bool) -> Result<()> {
    let board = load_board(repo)?;
    if json {
        write_json(&Envelope::ok(&board));
        return Ok(());
    }
    let blocked = board
        .items
        .iter()
        .filter(|i| i.state == WorkItemState::Blocked)
        .collect();
    for (label, group) in [
        ("READY", board.ready_items().collect::<Vec<&WorkItem>>()),
        ("DEFERRED", board.deferred_items().collect()),
        ("ON HOLD", board.held_items().collect()),
        ("BLOCKED", blocked),
    ] {
        write_line(&format!("{label} ({})", group.len()));
        for item in group {
            write_line(&format!("  {}", item_line(item)));
        }
    }
    write_line(&format!("DELIVERED ({})", board.delivered.len()));
    for id in &board.delivered {
        write_line(&format!("  {id}"));
    }
    if !board.cycles.is_empty() {
        write_line(&format!("CYCLES ({})", board.cycles.len()));
        for cycle in &board.cycles {
            write_line(&format!("  {}", cycle.join(" <-> ")));
        }
    }
    Ok(())
}

/// `kalibr show <ID>`: header, metadata and Markdown body of one open or delivered item.
pub fn show(repo: &Path, json: bool, id: &str) -> Result<()> {
    let item = show_item(repo, id)?;
    if json {
        write_json(&Envelope::ok(&item));
        return Ok(());
    }
    write_line(&item_line(&item));
    write_line(&format!("path: {}", item.path.display()));
    if let Some(commit) = &item.delivered_commit {
        write_line(&format!("delivered_commit: {commit}"));
    }
    write_line(&format!("lane: {}", item.meta.lane));
    if !item.meta.depends_on.is_empty() {
        write_line(&format!("depends_on: {}", item.meta.depends_on.join(", ")));
    }
    if !item.meta.source.is_empty() {
        write_line(&format!("source: {}", item.meta.source.join(", ")));
    }
    if let Some(paths) = &item.meta.paths {
        if paths.is_empty() {
            write_line("paths: (item file only)");
        } else {
            write_line(&format!("paths: {}", paths.join(", ")));
        }
    }
    write_line("");
    write_line(item.body.trim_end());
    Ok(())
}

fn item_line(item: &WorkItem) -> String {
    let mut line = format!(
        "{} [{}/{}] {} {}",
        item.meta.id,
        item.meta.priority.as_str(),
        item.meta.rank,
        item.state.as_str(),
        item.meta.title
    );
    if !item.unmet_dependencies.is_empty() {
        line.push_str(&format!(
            " (waiting on: {})",
            item.unmet_dependencies.join(", ")
        ));
    }
    if let Some(reason) = &item.meta.on_hold {
        line.push_str(&format!(" (on hold: {reason})"));
    }
    line
}
