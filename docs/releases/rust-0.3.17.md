# Agenturm Rust 0.3.17

## Cockpit and prompts

Open the cockpit to select recent sessions while older history loads. The collector builds a session index in the background and prioritizes changed transcripts. Idle refreshes reuse the existing roster.

On Linux, press P on a session or open its Prompts tab to read the latest verified local prompt. Use [ and ] for adjacent prompts. Live discovery now finds sessions omitted by an old archive source list. Prompt text opens directly, including after a previous private-content revocation. Tool payloads keep their separate permissions.

The command center highlights sessions that need attention. When a matching user service is installed, it can collect native sessions and OTLP telemetry while the cockpit is closed.

## Upgrade

Quit older Agenturm processes and stop older collectors before starting 0.3.17. The first writer upgrades history to schema 30. Older versions cannot open the upgraded database.

For custom embedded collection, copy your existing sources.json to live-sources.json beside history.sqlite. Explicit archive reads continue using sources.json, and managed collectors use the configuration in their service unit.

Native downloads are available for Linux x86-64 and ARM64 with glibc 2.39 or newer, and for Apple Silicon with macOS 13 or newer. Each archive includes a separate SHA-256 checksum file.
