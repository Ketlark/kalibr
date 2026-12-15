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
                rank: 0,
                lane: "core".to_string(),
                depends_on: deps.iter().map(|d| (*d).to_string()).collect(),
                source: Vec::new(),
            },
            body: String::new(),
            path: PathBuf::from(format!("{id}.md")),
            state: WorkItemState::Blocked,
            unmet_dependencies: Vec::new(),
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
            rank,
            lane: "feature".to_string(),
            depends_on: deps.iter().map(|d| (*d).to_string()).collect(),
            source: Vec::new(),
        },
        format!("Body of {id}\n"),
        PathBuf::from(format!("docs/work-items/{id}.md")),
    )
}

fn board_ids(items: &[WorkItem]) -> Vec<&str> {
    items.iter().map(|i| i.meta.id.as_str()).collect()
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
                        rank: 0,
                        lane: "core".to_string(),
                        depends_on: deps,
                        source: Vec::new(),
                    },
                    body: String::new(),
                    path: PathBuf::from(format!("{}.md", NODES[u])),
                    state: WorkItemState::Blocked,
                    unmet_dependencies: Vec::new(),
                }
            })
            .collect();

        assert_eq!(find_cycles(&items), expected, "graph mask={mask:#011b}");
    }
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
