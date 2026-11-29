# Repository instructions

- Always commit completed changes. Do not leave finished work uncommitted unless the user explicitly asks you not to commit.

## Pluggable architecture

- Keep Agenturm development within the [workspace and plugin architecture](docs/rust-workspace-architecture.md). Implement provider-specific parsing and behavior in the appropriate harness, connector, or capability provider. Register it through the existing extension point for that plugin family.
- Make shared features work from typed contracts and admitted observations. A new provider using an existing contract must work without adding provider-name branches to the host, store, domain, CLI, or TUI. Keep validation, persistence, and permission enforcement with their existing owners.
- When adding or changing an extension contract, preserve compatibility with existing plugins and stored histories. Verify the change through the normal registration or configured-adapter path using a synthetic plugin fixture.
