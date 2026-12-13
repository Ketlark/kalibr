# Paseo adapter (`adapters/paseo`)

Implemented by work item `ADAPTER-PASEO-PLUGIN`.

## Rules
- Keep **zero business logic** in TypeScript: every read/write calls the `kalibr` binary with `--json` via `@getpaseo/plugin/server` `execCommand`.
- Planned Paseo surfaces:
  - `addWorkspacePanel` / `addScreen`: Work Items board (`kalibr board --json`) with one-click workspace launch.
  - `addNewWorkspaceItem`: Work Item picker pre-filling branch name and `workspace.metadata.workItem`.
  - `addAttachmentSource`: `@work-item` attachment in the composer.
  - `addHeaderButton`: `Finish` action invoking `kalibr finish --json` and archiving finished workspace agents.
  - `addScreen`: Delivery metrics view (`kalibr stats --json`).
