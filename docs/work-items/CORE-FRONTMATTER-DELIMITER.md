+++
id = "CORE-FRONTMATTER-DELIMITER"
title = "Parse work-item frontmatter delimiters without splitting multiline TOML strings"
priority = "p2"
rank = 78
lane = "core"
depends_on = []
source = ["crates/core/src/work_item/parse.rs", "docs/testing-strategy.md §5.3"]
+++

`TEST-PROPTEST-EVAL` found that `parse_work_item` splits on the first line that is exactly `+++` before handing the frontmatter to `toml::from_str`. A valid `WorkItemMeta` whose string field serializes as a TOML multiline string containing a bare `+++` line therefore does not round-trip. It is rejected with an `invalid frontmatter` error rather than misparsed, so no data is silently lost.

Minimal counterexample, as produced by `toml::to_string` inside `+++` delimiters:

```markdown
+++
id = "A"
title = """
line1
+++
line2"""
priority = "p0"
+++
```

## Scope
- Make the closing-delimiter search ignore `+++` lines inside TOML multiline strings, or pick the smallest robust alternative, and document the rule in `docs/architecture.md`.
- Add the counterexample as a regression test in `crates/core/src/work_item/parse.rs`. It must fail against the current parser. Extend `parse_work_item_round_trips_and_tolerates_adversarial_inputs` with a `+++` line in a multiline value.

## Non-goals
- No new frontmatter format and no dependency.
- No change to BOM / CRLF handling or to existing error messages for genuinely malformed documents.

## Acceptance criteria
- The counterexample parses and round-trips. Every existing parser test still passes unchanged.
- Full verification gate passes.
