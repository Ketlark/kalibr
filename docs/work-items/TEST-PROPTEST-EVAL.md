+++
id = "TEST-PROPTEST-EVAL"
title = "Evaluate minimal proptest for unbounded structured domains"
priority = "p2"
rank = 80
lane = "core"
depends_on = ["TEST-MUTANT-GAPS-CORE"]
source = ["docs/testing-strategy.md §5, §8, §10"]
+++

Deterministic generators cover the bounded domains: `TailBuffer` grids and the 3-vertex graphs. Unbounded structured inputs are a different case: `required_on` glob patterns, work-item frontmatter documents, and future retro inputs. For these, automatic shrinking may pay for the dependency. The minimal `proptest` (`default-features = false, features = ["std"]`) adds about 16 lockfile packages and about 5 s to a clean compile. It does not trip the architecture dependency guard.

## Scope
- Prototype these properties with minimal `proptest`, as a dev-dependency of `crates/core` only:
  - `review` glob matching against an independent reference matcher: `*` never crosses `/`, `**` matches zero or more whole segments, and adversarial patterns stay fast;
  - `parse_work_item` round-trip, BOM and CRLF equivalence, and that it never panics.
- Compare against deterministic generators on three counts: bugs found, quality of the counterexamples, compile time, and test time.

## Acceptance criteria
- A short written decision is added to `docs/testing-strategy.md` §5, adopting or rejecting proptest with the measured evidence.
- If adopted: dev-dependency only, total property runtime under 500 ms, a fixed seed or regression file for reproducibility, and the full gate passing.
- If rejected: no dependency is added. Any valuable generated cases are kept as deterministic tests.
