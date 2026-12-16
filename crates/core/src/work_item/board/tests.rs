use super::*;
use crate::work_item::Priority;

#[test]
fn find_cycles_reports_two_cycle_and_self_loop() {
    fn item(id: &str, deps: &[&str]) -> WorkItem {
        WorkItem {
            meta: WorkItemMeta {
                id: id.to_string(),
                title: id.to_string(),
                priority: Priority::P0,
                on_hold: None,
                rank: 0,
                lane: "core".to_string(),
                depends_on: deps.iter().map(|d| (*d).to_string()).collect(),
                source: Vec::new(),
                paths: None,
            },
            body: String::new(),
            path: PathBuf::from(format!("{id}.md")),
            state: WorkItemState::Blocked,
            unmet_dependencies: Vec::new(),
            delivered_commit: None,
        }
    }
    let items = vec![
        item("A", &["B"]),
        item("B", &["A"]),
        item("C", &["C"]),
        item("D", &["A"]),
    ];
    assert_eq!(
        find_cycles(&items),
        vec![
            vec!["A".to_string(), "B".to_string()],
            vec!["C".to_string()]
        ]
    );
}

fn parsed_item(
    id: &str,
    priority: Priority,
    rank: u32,
    deps: &[&str],
) -> (WorkItemMeta, String, PathBuf) {
    (
        WorkItemMeta {
            id: id.to_string(),
            title: format!("Title of {id}"),
            priority,
            on_hold: None,
            rank,
            lane: "feature".to_string(),
            depends_on: deps.iter().map(|d| (*d).to_string()).collect(),
            source: Vec::new(),
            paths: None,
        },
        format!("Body of {id}\n"),
        PathBuf::from(format!("docs/work-items/{id}.md")),
    )
}

fn held_item(
    id: &str,
    priority: Priority,
    rank: u32,
    deps: &[&str],
) -> (WorkItemMeta, String, PathBuf) {
    let (mut meta, body, path) = parsed_item(id, priority, rank, deps);
    meta.on_hold = Some(format!("hold reason of {id}"));
    (meta, body, path)
}

fn held_ids(board: &Board) -> Vec<&str> {
    board.held_items().map(|i| i.meta.id.as_str()).collect()
}

fn board_ids(items: &[WorkItem]) -> Vec<&str> {
    items.iter().map(|i| i.meta.id.as_str()).collect()
}

fn deferred_ids(board: &Board) -> Vec<&str> {
    board.deferred_items().map(|i| i.meta.id.as_str()).collect()
}

#[test]
fn resolve_board_lists_unmet_dependencies_sorted_and_deduplicated() {
    let board = resolve_board(
        vec![
            parsed_item("A", Priority::P0, 1, &[]),
            parsed_item("B", Priority::P0, 2, &[]),
            parsed_item("C", Priority::P0, 3, &["B", "A", "B"]),
        ],
        BTreeSet::new(),
    );
    let Ok(c) = board.get("C") else {
        panic!("expected C on board");
    };
    assert_eq!(c.state, WorkItemState::Blocked);
    assert_eq!(c.unmet_dependencies, vec!["A".to_string(), "B".to_string()]);
    assert_eq!(board_ids(&board.ready()), vec!["A", "B"]);
}

#[test]
fn resolve_board_marks_unknown_dependency_as_unmet_without_cycle() {
    let board = resolve_board(
        vec![parsed_item("A", Priority::P0, 1, &["GHOST"])],
        BTreeSet::new(),
    );
    assert_eq!(board.items[0].state, WorkItemState::Blocked);
    assert_eq!(board.items[0].unmet_dependencies, vec!["GHOST".to_string()]);
    assert!(board.cycles.is_empty());
}

#[test]
fn resolve_board_sorts_items_by_priority_rank_then_id() {
    let board = resolve_board(
        vec![
            parsed_item("Z", Priority::P0, 1, &[]),
            parsed_item("B", Priority::P1, 1, &[]),
            parsed_item("A", Priority::P1, 1, &[]),
            parsed_item("C", Priority::P0, 0, &[]),
            parsed_item("W", Priority::Later, 0, &[]),
            parsed_item("P2", Priority::P2, 5, &[]),
        ],
        BTreeSet::new(),
    );
    assert_eq!(board_ids(&board.items), vec!["C", "Z", "A", "B", "P2", "W"]);
}

#[test]
fn resolve_board_detects_two_cycle_and_self_loop() {
    let board = resolve_board(
        vec![
            parsed_item("A", Priority::P0, 1, &["B"]),
            parsed_item("B", Priority::P0, 2, &["A"]),
            parsed_item("S", Priority::P0, 3, &["S"]),
            parsed_item("T", Priority::P0, 4, &["A"]),
            parsed_item("OK", Priority::P0, 5, &[]),
        ],
        BTreeSet::new(),
    );
    assert_eq!(
        board.cycles,
        vec![
            vec!["A".to_string(), "B".to_string()],
            vec!["S".to_string()]
        ]
    );
    assert_eq!(board_ids(&board.ready()), vec!["OK"]);
    for id in ["A", "B", "S", "T"] {
        let Ok(item) = board.get(id) else {
            panic!("expected {id} on board");
        };
        assert_eq!(item.state, WorkItemState::Blocked, "{id}");
    }
}

#[test]
fn find_cycles_matches_reachability_oracle_for_all_512_three_vertex_graphs() {
    const NODES: [&str; 3] = ["A", "B", "C"];

    for mask in 0..512u16 {
        let mut adj = [[false; 3]; 3];
        for (u, row) in adj.iter_mut().enumerate() {
            for (v, cell) in row.iter_mut().enumerate() {
                let bit = u * 3 + v;
                *cell = (mask & (1u16 << bit)) != 0;
            }
        }

        // Independent Floyd-Warshall transitive closure for >=1-step reachability.
        let mut reach = adj;
        for k in 0..3 {
            for i in 0..3 {
                for j in 0..3 {
                    if reach[i][k] && reach[k][j] {
                        reach[i][j] = true;
                    }
                }
            }
        }

        let mut expected: BTreeSet<Vec<String>> = BTreeSet::new();
        for (u, reach_u) in reach.iter().enumerate() {
            if !reach_u[u] {
                continue;
            }
            let mut component = Vec::new();
            for (v, reach_v) in reach.iter().enumerate() {
                if reach_u[v] && reach_v[u] {
                    component.push(NODES[v].to_string());
                }
            }
            expected.insert(component);
        }
        let expected: Vec<Vec<String>> = expected.into_iter().collect();

        let items: Vec<WorkItem> = (0..3)
            .map(|u| {
                let deps: Vec<String> = (0..3)
                    .filter(|&v| adj[u][v])
                    .map(|v| NODES[v].to_string())
                    .collect();
                WorkItem {
                    meta: WorkItemMeta {
                        id: NODES[u].to_string(),
                        title: NODES[u].to_string(),
                        priority: Priority::P0,
                        on_hold: None,
                        rank: 0,
                        lane: "core".to_string(),
                        depends_on: deps,
                        source: Vec::new(),
                        paths: None,
                    },
                    body: String::new(),
                    path: PathBuf::from(format!("{}.md", NODES[u])),
                    state: WorkItemState::Blocked,
                    unmet_dependencies: Vec::new(),
                    delivered_commit: None,
                }
            })
            .collect();

        assert_eq!(find_cycles(&items), expected, "graph mask={mask:#011b}");
    }
}

#[test]
fn ready_offers_only_actionable_unheld_items_and_the_rest_are_listed_apart() {
    let board = resolve_board(
        vec![
            parsed_item("P0", Priority::P0, 1, &[]),
            parsed_item("P1", Priority::P1, 1, &[]),
            parsed_item("P2", Priority::P2, 1, &[]),
            parsed_item("LATER", Priority::Later, 1, &[]),
            held_item("HELD-P0", Priority::P0, 0, &[]),
            held_item("HELD-LATER", Priority::Later, 2, &[]),
        ],
        BTreeSet::new(),
    );
    assert_eq!(board_ids(&board.ready()), vec!["P0", "P1", "P2"]);
    assert_eq!(deferred_ids(&board), vec!["LATER"]);
    assert_eq!(held_ids(&board), vec!["HELD-P0", "HELD-LATER"]);
    // Held and deferred items stay on the board, ready by dependency state.
    assert_eq!(
        board_ids(&board.items),
        vec!["HELD-P0", "P0", "P1", "P2", "LATER", "HELD-LATER"]
    );
    for id in ["LATER", "HELD-P0", "HELD-LATER"] {
        let Ok(item) = board.get(id) else {
            panic!("expected {id} on board");
        };
        assert_eq!(item.state, WorkItemState::Ready, "{id}");
        assert!(item.unmet_dependencies.is_empty(), "{id}");
    }
}

#[test]
fn deferred_and_held_items_with_unmet_dependencies_are_blocked_and_in_no_list() {
    let board = resolve_board(
        vec![
            parsed_item("L", Priority::Later, 1, &["GHOST"]),
            held_item("H", Priority::P0, 1, &["L"]),
        ],
        BTreeSet::new(),
    );
    assert!(board.ready().is_empty());
    assert!(deferred_ids(&board).is_empty());
    assert!(held_ids(&board).is_empty());
    for id in ["L", "H"] {
        let Ok(item) = board.get(id) else {
            panic!("expected {id} on board");
        };
        assert_eq!(item.state, WorkItemState::Blocked, "{id}");
    }
}

#[test]
fn actionable_item_depending_on_an_open_deferred_or_held_item_stays_blocked() {
    let board = resolve_board(
        vec![
            parsed_item("A", Priority::P1, 1, &["L"]),
            parsed_item("B", Priority::P0, 1, &["H"]),
            parsed_item("L", Priority::Later, 1, &[]),
            held_item("H", Priority::P2, 1, &[]),
        ],
        BTreeSet::new(),
    );
    assert!(board.ready().is_empty());
    assert_eq!(deferred_ids(&board), vec!["L"]);
    assert_eq!(held_ids(&board), vec!["H"]);
    for (id, dep) in [("A", "L"), ("B", "H")] {
        let Ok(item) = board.get(id) else {
            panic!("expected {id} on board");
        };
        assert_eq!(item.state, WorkItemState::Blocked, "{id}");
        assert_eq!(item.unmet_dependencies, vec![dep.to_string()], "{id}");
    }
}

#[test]
fn cycles_through_deferred_and_held_items_are_still_reported() {
    let board = resolve_board(
        vec![
            parsed_item("L", Priority::Later, 1, &["H"]),
            held_item("H", Priority::P1, 1, &["L"]),
            parsed_item("S", Priority::Later, 2, &["S"]),
        ],
        BTreeSet::new(),
    );
    assert_eq!(
        board.cycles,
        vec![
            vec!["H".to_string(), "L".to_string()],
            vec!["S".to_string()]
        ]
    );
    assert!(deferred_ids(&board).is_empty());
    assert!(held_ids(&board).is_empty());
}

#[test]
fn board_get_returns_item_or_not_found() {
    let board = resolve_board(
        vec![parsed_item("A", Priority::P0, 1, &[])],
        BTreeSet::new(),
    );
    assert!(matches!(
        board.get("NOPE"),
        Err(Error::WorkItem(WorkItemError::NotFound { ref id })) if id == "NOPE"
    ));
    assert!(matches!(board.get("A"), Ok(ref item) if item.meta.id == "A"));
}
