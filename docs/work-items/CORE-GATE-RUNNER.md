+++
id = "CORE-GATE-RUNNER"
title = "Execute repository quality gate from .delivery.toml with structured output"
priority = "p0"
rank = 20
lane = "core"
depends_on = []
source = ["docs/architecture.md §2"]
+++

Implement deterministic gate execution in `kalibr-core` and wire `kalibr gate [--base <ref>] [--json]`.

## Acceptance criteria
- Reads `[gate].command` from `.delivery.toml`, expanding `{{base}}` with `--base` or `config.base_branch`.
- Returns a clean structured error when `[gate]` is not configured.
- Captures exit code, duration in milliseconds, and bounded stdout/stderr tail for `--json`, while streaming or printing clearly in human mode.
- Propagates non-zero exit status cleanly when the gate fails.
- Tested with isolated temp repositories (passing command, failing command, `{{base}}` expansion, missing `[gate]`).
