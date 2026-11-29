#!/bin/sh
set -eu

cargo test -p agenturm-app --test attention codex_approval_and_kiro_input_resolve_by_runtime_and_replay_cleanly -- --nocapture
cargo test -p agenturm-ui attention_demo_rows_name_codex_approval_kiro_input_and_quiet_activity
