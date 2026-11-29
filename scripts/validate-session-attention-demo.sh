#!/bin/sh
set -eu

cd "$(dirname "$0")/.."

cargo test --locked -p agenturm-app --test attention codex_approval_and_kiro_input_resolve_by_runtime_and_replay_cleanly -- --nocapture
cargo test --locked -p agenturm-ui attention_demo_rows_name_codex_approval_kiro_input_and_quiet_activity

if [ "${1:-}" = --timing ]; then
    cargo test --locked -p agenturm-app --test attention live_fixture_receipt_to_visible_roster_latency -- --ignored --nocapture
fi
