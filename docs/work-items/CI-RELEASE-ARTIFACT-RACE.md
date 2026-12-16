+++
id = "CI-RELEASE-ARTIFACT-RACE"
title = "Release workflow: stop re-downloading the artifact the host job just uploaded"
priority = "p1"
rank = 5
lane = "ci"
depends_on = []
source = ["Release runs 49815534904 (v0.2.2) and 49853613581 (v0.2.3), attempt 1", "https://github.com/actions/download-artifact/issues/505"]
paths = [".github/workflows/release.yml", "dist-workspace.toml"]
+++

The first attempt of the v0.2.2 and v0.2.3 releases failed in the `host` job, at the `Download GitHub Artifacts` step, with `No artifacts found for ID`. Both times the missing ID was `artifacts-dist-manifest`, which the step before had uploaded in the same job. Since about 2026-11-20 the GitHub artifact service often cannot serve an artifact in the step right after its upload (actions/download-artifact#505, still open). A rerun passes only because by then the artifact is available.

The job does not need that round trip. It has already fetched every other artifact into `target/distrib/`, and `dist-manifest.json` is a local file.

## Decisions
- The `host` job copies the files of its first fetch into `artifacts/` before `dist host`. The `Cleanup` step adds the local `dist-manifest.json` there. The second `download-artifact` step is removed. The `artifacts-dist-manifest` upload stays.
- `dist-workspace.toml` sets `allow-dirty = ["ci"]`, because `dist plan` refuses a `release.yml` that differs from the generated one.
- No retry wrapper. The fetches across jobs read artifacts uploaded minutes before and have never failed here.

## Acceptance criteria
- `dist plan` (cargo-dist 0.34.0) passes. Without `allow-dirty` it refuses the edited workflow.
- `actionlint` reports the same findings as before the change.
- The next release passes on its first attempt and publishes the same 21 assets as v0.2.3.
