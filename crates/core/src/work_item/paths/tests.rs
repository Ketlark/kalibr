use super::*;

const ITEM: &str = "docs/work-items/A.md";

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn outside(globs: &[&str], changed: &[&str]) -> Vec<String> {
    paths_outside(&strings(globs), ITEM, &strings(changed))
}

#[test]
fn paths_inside_the_globs_are_allowed_and_the_others_listed_in_order() {
    assert_eq!(
        outside(
            &["crates/core/**", "docs/*.md"],
            &[
                "docs/z.md",
                "crates/core/src/a.rs",
                "docs/deep/b.md",
                "README.md",
                "crates/cli/c.rs",
            ]
        ),
        strings(&["docs/deep/b.md", "README.md", "crates/cli/c.rs"])
    );
}

#[test]
fn double_star_spans_zero_or_more_directories() {
    assert!(outside(&["src/**/mod.rs"], &["src/mod.rs", "src/a/b/mod.rs"]).is_empty());
    assert_eq!(
        outside(&["src/**/mod.rs"], &["src/a/mod.rs.bak", "other/mod.rs"]),
        strings(&["src/a/mod.rs.bak", "other/mod.rs"])
    );
}

#[test]
fn the_item_file_is_allowed_even_when_no_glob_matches_it() {
    assert!(outside(&["src/**"], &[ITEM]).is_empty());
    assert_eq!(
        outside(&["src/**"], &[ITEM, "docs/other.md"]),
        strings(&["docs/other.md"])
    );
}

#[test]
fn an_empty_list_allows_only_the_item_file() {
    assert_eq!(outside(&[], &[ITEM, "a.rs"]), strings(&["a.rs"]));
}

#[test]
fn well_formed_globs_have_no_problem() {
    for glob in ["a.rs", "crates/core/**", "**", "src/**/*.rs", "docs/?.md"] {
        assert_eq!(path_glob_problem(glob), None, "{glob}");
    }
}

#[test]
fn globs_that_can_never_match_are_explained() {
    for (glob, fragment) in [
        ("", "empty"),
        ("/abs/path", "relative"),
        ("a\\b", "`/`"),
        ("a//b", "empty segment"),
        ("a/", "empty segment"),
        ("./a", "`.`"),
        ("a/../b", "`..`"),
    ] {
        let problem = path_glob_problem(glob).unwrap_or_default();
        assert!(problem.contains(fragment), "{glob:?}: {problem:?}");
    }
}
