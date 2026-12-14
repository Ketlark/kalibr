+++
id = "REL-DIST"
title = "Release pipeline: prebuilt binaries, checksums and shell / PowerShell installers"
priority = "p0"
rank = 20
lane = "tooling"
depends_on = []
source = ["README.md §Install", "V1 plan (Neon + Astra advisory, 2026-12-14)"]
+++

kalibr installs only through `cargo install --git`. V1 needs a one-line install (`curl … | sh`, `irm … | iex`) backed by GitHub Releases, and a proven upgrade path for `CLI-SELF-UPDATE`.

## Scope
- Set up cargo-dist (`dist`), pinned to an exact version, to build on every `v*` tag:
  - targets: `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-pc-windows-msvc`;
  - installers: `shell` and `powershell`, with checksums; `install-updater = true` (separate updater binary, not a dependency of the workspace);
  - GitHub Release created by the workflow; prerelease tags (`v0.1.0-rc.N`) marked as prereleases.
- The generated workflow must not weaken the existing CI and must keep third-party actions pinned the way `ci.yml` does.
- Add a post-release verification workflow (manual dispatch + after release) that, on ubuntu, macOS and Windows runners, installs a given version with the published installer, asserts `kalibr --version`, runs `kalibr init` + `kalibr check` in a scratch repository, then **upgrades** from the previous release with the installed updater and asserts the new version.
- **Feasibility spike (part of this lot)**: publish `v0.1.0-rc.1`, then `v0.1.0-rc.2`, and record in `docs/architecture.md` (new "Distribution" section) what was observed on each OS: install location, updater behaviour on Windows (running executable), whether a corrupted artifact is rejected by checksum, and any limitation. If the updater is not reliable on an OS, say so; `CLI-SELF-UPDATE` adapts to the evidence.
- README "Install" section: installer one-liners first, `cargo install` second, uninstall instructions.

## Non-goals
- No Homebrew tap, npm wrapper, MSI or crates.io publication in V1.
- No HTTP or TLS crate in the workspace (`FORBIDDEN_CRATES` stays as is).

## Acceptance criteria
- A `v*` tag produces a GitHub Release with five archives, checksums, `kalibr-installer.sh` and `kalibr-installer.ps1`.
- The verification workflow is green on the three OS families for install and for upgrade between two release candidates, or the documented limitation names the exact failing case.
- `cargo test --workspace` and the architecture dependency guard are unaffected.
