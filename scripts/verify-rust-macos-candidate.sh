#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 || $(uname -s) != Darwin || $(uname -m) != arm64 ]]; then
    echo "Usage on an Apple Silicon Mac: $0 <agenturm-version-macos-aarch64.tar.gz>" >&2
    exit 2
fi
command -v jq >/dev/null 2>&1 || { echo "jq is required" >&2; exit 1; }
command -v sqlite3 >/dev/null 2>&1 || { echo "sqlite3 is required" >&2; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "python3 is required" >&2; exit 1; }
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
cockpit_helper="$script_dir/macos_candidate_cockpit.py"
[[ -f $cockpit_helper ]] || { echo "Missing packaged cockpit verifier helper: $cockpit_helper" >&2; exit 1; }

archive=$1
name=${archive##*/}
[[ $name =~ ^agenturm-[0-9]+\.[0-9]+\.[0-9]+-macos-aarch64\.tar\.gz$ ]] || { echo "Unexpected macOS candidate archive" >&2; exit 2; }
archive_dir=$(cd "$(dirname "$archive")" && pwd -P)
archive="$archive_dir/$name"
[[ -f $archive && ! -L $archive && -f $archive.sha256 ]] || { echo "Candidate requires a regular archive and SHA-256 sidecar" >&2; exit 2; }
(cd "$archive_dir" && shasum -a 256 --check "$name.sha256")
archive_sha=$(shasum -a 256 "$archive" | awk '{print $1}')

work=$(mktemp -d "${TMPDIR:-/tmp}/agenturm-macos-candidate.XXXXXXXX")
work=$(cd "$work" && pwd -P)
trap 'rm -rf "$work"' EXIT
bundle_name=${name%.tar.gz}
tar -xzf "$archive" -C "$work" -- "$bundle_name"
bundle="$work/$bundle_name"
app="$bundle/bin/agenturm"
host="$bundle/bin/agenturm-plugin-host"
catalog="$bundle/agenturm-plugins.json"
for required in "$app" "$host" "$catalog" "$bundle/release-metadata.json"; do
    [[ -f $required && ! -L $required ]] || { echo "Bundle is missing regular file: $required" >&2; exit 1; }
done
[[ -x $app && -x $host ]] || { echo "Bundle executables are not executable" >&2; exit 1; }

home="$work/home"
empty_path="$work/empty-path"
state="$work/state"
tmp="$work/tmp"
mkdir -p "$home" "$empty_path" "$state" "$tmp"

checks=0
passed() { checks=$((checks + 1)); }

# Exercise the exact packaged executables with no Python, Rust, or inherited PATH.
isolated=(env -i HOME="$home" PATH="$empty_path" TMPDIR="$tmp" LANG=C.UTF-8 "$app")
version=$("${isolated[@]}" --version)
[[ $version =~ ^agenturm\ [0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Unexpected application version: $version" >&2; exit 1; }
version_number=${version#agenturm }
[[ $bundle_name == "agenturm-${version_number}-macos-aarch64" ]] || { echo "Archive/application version mismatch" >&2; exit 1; }
passed

# Preserve the published target, signing, feature and adapter metadata contract.
jq -e '
  .schema_version == 1 and
  .target == "aarch64-apple-darwin" and
  .architectures == ["arm64"] and
  .minimum_macos == "13.0" and
  .distribution == "direct-github-release" and
  .signature == "unsigned" and
  .notarization == "none" and
  .integrity == "HTTPS download plus SHA-256 sidecar" and
  .collection_mode == "foreground-cockpit" and
  (.unsupported | sort) == (["x86_64-apple-darwin","Rosetta","systemd","managed-background-service","Linux-only-process-inspection","workspace-backup-restore","private-content-capture"] | sort)
' "$bundle/release-metadata.json" >/dev/null
passed
jq -e '
  .version == 1 and
  (.plugins | map(.plugin_id) | sort) == [
    "example.rust-claude-harness", "example.rust-codex-harness",
    "example.rust-kiro-harness", "example.rust-opencode-harness",
    "example.rust-pi-harness"
  ] and
  (.plugins | all(
    .protocol == 1 and
    .features == ["source-adapter/1", "configured-root/1"] and
    .observation_format == "agenturm-observations/1" and
    (.adapter | test("^bin/agenturm-(codex|claude|pi|kiro|opencode)-harness$"))
  ))
' "$catalog" >/dev/null
for adapter in codex claude pi kiro opencode; do
    executable="bin/agenturm-$adapter-harness"
    [[ -x $bundle/$executable ]] || { echo "Bundle is missing executable adapter: $executable" >&2; exit 1; }
    expected=$(jq -er --arg adapter "$executable" --arg plugin "example.rust-$adapter-harness" \
        '.plugins[] | select(.plugin_id == $plugin and .adapter == $adapter) | .sha256' "$catalog")
    actual=$(shasum -a 256 "$bundle/$executable" | awk '{print $1}')
    [[ $expected == "$actual" ]] || { echo "Bundle adapter digest mismatch: $executable" >&2; exit 1; }
    discovery=$(jq -er --arg plugin "example.rust-$adapter-harness" \
        '.plugins[] | select(.plugin_id == $plugin) | .discovery.namespace' "$catalog")
    [[ $discovery == "$adapter" ]] || { echo "Bundle discovery namespace mismatch: $adapter" >&2; exit 1; }
done
passed

# --- Existing packaged regression: Codex/Pi usage collection, reopen, backup ---
codex="$home/.codex/sessions/2026/11/20"
pi="$home/.pi/agent/sessions/project"
mkdir -p "$codex" "$pi"
cat > "$codex/session.jsonl" <<'JSONL'
{"type":"session_meta","payload":{"id":"bundle-codex-session"}}
{"type":"event_msg","timestamp":"2026-11-20T12:00:00Z","payload":{"type":"task_started","turn_id":"turn-1"}}
{"type":"token_usage_record","timestamp":"2026-11-20T12:00:02Z","payload":{"type":"token_usage_record","turn_id":"turn-1","response_id":"response-1","usage":{"input_tokens":7,"output_tokens":3,"total_tokens":10}}}
{"type":"event_msg","timestamp":"2026-11-20T12:00:03Z","payload":{"type":"task_complete","turn_id":"turn-1"}}
{"type":"event_msg","timestamp":"2026-11-20T12:00:04Z","payload":{"type":"task_started","turn_id":"turn-2"}}
JSONL
cat > "$pi/session.jsonl" <<'JSONL'
{"type":"session","id":"bundle-pi-session"}
{"type":"message","id":"assistant-1","timestamp":"2026-11-20T12:00:01Z","message":{"role":"assistant","stopReason":"stop","usage":{"input":8,"output":3},"content":[]}}
JSONL

config="$state/sources.json"
db="$home/Library/Application Support/Agenturm/Rust/history.sqlite"
mkdir -p "$(dirname "$db")"
"${isolated[@]}" discover --sessions-per-harness 1 > "$config"
jq -e '[.sources[].plugin_id] | sort == ["example.rust-codex-harness", "example.rust-pi-harness"]' "$config" >/dev/null
passed
"${isolated[@]}" collect --config "$config" --db "$db" > "$state/collect.log"
grep -q 'ACK sent=true' "$state/collect.log"
passed
"${isolated[@]}" query --db "$db" > "$state/query.json"
jq -e '
  [.observations[] | select(.observation.kind == "usage") |
    [.identity.session_id, .observation.input_tokens, .observation.output_tokens]]
  | sort == [["bundle-codex-session", 7, 3], ["bundle-pi-session", 8, 3]]
' "$state/query.json" > /dev/null
passed

"${isolated[@]}" collect --config "$config" --db "$db" > "$state/reopen.log"
grep -q 'ACK sent=true' "$state/reopen.log"
"${isolated[@]}" query --db "$db" > "$state/reopened-query.json"
cmp "$state/query.json" "$state/reopened-query.json"
"${isolated[@]}" backup --db "$db" --output "$state/backup.sqlite"
"${isolated[@]}" query --db "$state/backup.sqlite" > "$state/backup-query.json"
cmp "$state/query.json" "$state/backup-query.json"
passed
printf 'Verified packaged regression: isolated CLI, collection, query, reopen, and database backup\n'

# --- Mac Essentials synthetic fixture shared by explicit and live paths ---
BASE_TS="2026-11-20T12:00:00Z"
BASE_MS=1795176000000
CODEX_SESSION="shared-session-003"
CLAUDE_SESSION="shared-session-003"
PI_SESSION="pi-session-003"
PI_UNNAMED_SESSION="pi-unnamed-003"
OPENCODE_SESSION="ses_003p003"
OPENCODE_UNNAMED_SESSION="ses_unnamed_003"
KIRO_SESSION="sess_003p003"
CODEX_TURN="codex-turn-001"
CLAUDE_TURN="claude-turn-001"
PI_TURN="pi-turn-001"
KIRO_TURN="kiro-turn-001"
CODEX_TITLE="Codex explicit title"
CLAUDE_TITLE="Claude explicit title"
PI_TITLE="Pi explicit title"
OPENCODE_TITLE="OpenCode explicit title"
CODEX_PROMPT="review the synthetic Codex handoff"
CLAUDE_PROMPT="review the synthetic Claude handoff"
PI_PROMPT="review the synthetic Pi handoff"
PI_UNNAMED_PROMPT="unnamed synthetic Pi prompt"
OPENCODE_PROMPT="review the synthetic OpenCode handoff"
OPENCODE_UNNAMED_PROMPT="unnamed synthetic OpenCode prompt"
KIRO_PROMPT="review the synthetic Kiro handoff"
CODEX_ASSISTANT_PRIVATE="CODEX_ASSISTANT_PRIVATE_6a1d"
CODEX_TOOL_PRIVATE="CODEX_TOOL_PRIVATE_b2e4"
CODEX_OPERATION_PRIVATE="CODEX_OPERATION_PRIVATE_f0a9"
CLAUDE_ASSISTANT_PRIVATE="CLAUDE_ASSISTANT_PRIVATE_7c3e"
CLAUDE_TOOL_PRIVATE="CLAUDE_TOOL_PRIVATE_d4f5"
PI_ASSISTANT_PRIVATE="PI_ASSISTANT_PRIVATE_8e5f"
PI_TOOL_PRIVATE="PI_TOOL_PRIVATE_f6a7"
OPENCODE_ASSISTANT_PRIVATE="OPENCODE_ASSISTANT_PRIVATE_9a7b"
OPENCODE_TOOL_PRIVATE="OPENCODE_TOOL_PRIVATE_b8c9"
KIRO_ASSISTANT_PRIVATE="KIRO_ASSISTANT_PRIVATE_a3d2"
KIRO_TOOL_PRIVATE="KIRO_TOOL_PRIVATE_c5e4"
private_sentinels=(
    "$CODEX_ASSISTANT_PRIVATE" "$CODEX_TOOL_PRIVATE" "$CODEX_OPERATION_PRIVATE"
    "$CLAUDE_ASSISTANT_PRIVATE" "$CLAUDE_TOOL_PRIVATE"
    "$PI_ASSISTANT_PRIVATE" "$PI_TOOL_PRIVATE"
    "$OPENCODE_ASSISTANT_PRIVATE" "$OPENCODE_TOOL_PRIVATE"
    "$KIRO_ASSISTANT_PRIVATE" "$KIRO_TOOL_PRIVATE"
)

assert_no_private_file() {
    local file=$1 token
    for token in "${private_sentinels[@]}"; do
        if grep -Fq -- "$token" "$file"; then
            echo "Private sentinel leaked into $file: $token" >&2
            exit 1
        fi
    done
}
assert_text_absent_file() {
    local text=$1 file=$2
    if grep -Fq -- "$text" "$file"; then
        echo "Unexpected private text leaked into $file: $text" >&2
        exit 1
    fi
}
assert_file_absent_text() {
    local file=$1 text=$2
    if grep -Fq -- "$text" "$file"; then
        echo "Private user text leaked into $file: $text" >&2
        exit 1
    fi
}

write_fixture_home() {
    local fixture_home=$1
    local workspace="$fixture_home/workspaces/draft review – ünïcode"
    mkdir -p "$workspace" "$fixture_home/.codex/sessions/2026/11/20" \
        "$fixture_home/.claude/projects/workspaces-draft-review" \
        "$fixture_home/.pi/agent/sessions/draft-review" \
        "$fixture_home/Library/Application Support/opencode" \
        "$fixture_home/.kiro/sessions/$KIRO_SESSION"

    local codex_file="$fixture_home/.codex/sessions/2026/11/20/rollout-2026-11-20T12-00-00-shared-session-003.jsonl"
    cat > "$codex_file" <<JSONL
{"type":"session_meta","timestamp":"$BASE_TS","payload":{"id":"$CODEX_SESSION","cwd":"$workspace","model_provider":"fixture-provider","source":"cli"}}
{"type":"event_msg","timestamp":"$BASE_TS","payload":{"type":"task_started","turn_id":"$CODEX_TURN"}}
{"type":"event_msg","timestamp":"2026-11-20T12:00:01Z","payload":{"type":"item_completed","thread_id":"$CODEX_SESSION","turn_id":"$CODEX_TURN","item":{"type":"UserMessage","content":[{"type":"text","text":"$CODEX_PROMPT"}]}}}
{"type":"event_msg","timestamp":"2026-11-20T12:00:01.100Z","payload":{"type":"item_completed","thread_id":"$CODEX_SESSION","turn_id":"$CODEX_TURN","item":{"type":"AgentMessage","id":"codex-assistant-sentinel","phase":"final_answer","text":"$CODEX_ASSISTANT_PRIVATE"}}}
{"type":"event_msg","timestamp":"2026-11-20T12:00:01.200Z","payload":{"type":"item_completed","thread_id":"$CODEX_SESSION","turn_id":"$CODEX_TURN","item":{"type":"CommandExecution","id":"codex-tool-sentinel","command":"echo $CODEX_TOOL_PRIVATE","status":"completed","exit_code":0,"aggregated_output":"$CODEX_TOOL_PRIVATE","cwd":"/synthetic/prompt-fixture","environment":{}}}}
{"type":"event_msg","timestamp":"2026-11-20T12:00:01.300Z","payload":{"type":"item_completed","thread_id":"$CODEX_SESSION","turn_id":"$CODEX_TURN","item":{"type":"McpToolCall","id":"codex-operation-private","server":"fixture","tool":"alpha","status":"completed","arguments":{"query":"$CODEX_OPERATION_PRIVATE"},"result":{"content":"$CODEX_OPERATION_PRIVATE"}}}}
{"type":"event_msg","timestamp":"2026-11-20T12:00:02Z","payload":{"type":"task_complete","turn_id":"$CODEX_TURN"}}
JSONL
    printf '{"id":"%s","thread_name":"Codex index title","updated_at":"2026-11-20T12:00:02Z"}\n' \
        "$CODEX_SESSION" > "$fixture_home/.codex/session_index.jsonl"
    local codex_state="$fixture_home/.codex/state_5.sqlite"
    sqlite3 "$codex_state" <<SQL
CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT, \
 name TEXT, cwd TEXT, agent_nickname TEXT, agent_role TEXT, agent_path TEXT, \
 model_provider TEXT, updated_at_ms INTEGER, first_user_message TEXT);
INSERT INTO threads VALUES ('$CODEX_SESSION', '$codex_file', NULL, '$CODEX_TITLE', '$workspace', \
 NULL, NULL, NULL, 'fixture-provider', $((BASE_MS + 2000)), NULL);
SQL

    local claude_file="$fixture_home/.claude/projects/workspaces-draft-review/11111111-2222-3333-4444-555555555555.jsonl"
    cat > "$claude_file" <<JSONL
{"type":"summary","sessionId":"$CLAUDE_SESSION"}
{"type":"user","sessionId":"$CLAUDE_SESSION","uuid":"$CLAUDE_TURN","timestamp":"$BASE_TS","cwd":"$workspace","message":{"role":"user","content":"$CLAUDE_PROMPT"}}
{"type":"user","sessionId":"$CLAUDE_SESSION","uuid":"claude-meta-001","isMeta":true,"timestamp":"2026-11-20T12:00:01Z","message":{"role":"user","content":"synthetic metadata"}}
{"type":"custom-title","sessionId":"$CLAUDE_SESSION","customTitle":"$CLAUDE_TITLE"}
{"type":"ai-title","sessionId":"$CLAUDE_SESSION","aiTitle":"Claude inferred title"}
{"type":"assistant","sessionId":"$CLAUDE_SESSION","uuid":"claude-assistant-sentinel","timestamp":"2026-11-20T12:00:01.100Z","message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"text","text":"$CLAUDE_ASSISTANT_PRIVATE"},{"type":"tool_use","id":"toolu_prompt_sentinel","name":"Bash","input":{"command":"echo $CLAUDE_TOOL_PRIVATE"}}]}}
{"type":"user","sessionId":"$CLAUDE_SESSION","uuid":"claude-tool-result-sentinel","timestamp":"2026-11-20T12:00:01.200Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_prompt_sentinel","content":"$CLAUDE_TOOL_PRIVATE"}]}}
JSONL

    local pi_file="$fixture_home/.pi/agent/sessions/draft-review/2026-11-20T12-00-00_pi-session-003.jsonl"
    cat > "$pi_file" <<JSONL
{"type":"session","id":"$PI_SESSION","timestamp":"$BASE_TS","cwd":"$workspace"}
{"type":"session_info","sessionId":"$PI_SESSION","name":"$PI_TITLE"}
{"type":"message","id":"$PI_TURN","timestamp":"$BASE_TS","message":{"role":"user","content":"$PI_PROMPT"}}
{"type":"message","id":"pi-asst-001","timestamp":"2026-11-20T12:00:01Z","message":{"role":"assistant","stopReason":"stop","content":[]}}
{"type":"message","id":"pi-assistant-sentinel","timestamp":"2026-11-20T12:00:01.100Z","message":{"role":"assistant","stopReason":"toolUse","content":[{"type":"text","text":"$PI_ASSISTANT_PRIVATE"},{"type":"toolCall","id":"pi-tool-sentinel","name":"read","arguments":{"path":"/synthetic/$PI_TOOL_PRIVATE"}}]}}
{"type":"message","id":"pi-tool-result-sentinel","timestamp":"2026-11-20T12:00:01.200Z","message":{"role":"toolResult","toolCallId":"pi-tool-sentinel","toolName":"read","isError":false,"content":"$PI_TOOL_PRIVATE"}}
JSONL
    local pi_unnamed_file="$fixture_home/.pi/agent/sessions/draft-review/2026-11-20T12-00-00_pi-unnamed-003.jsonl"
    cat > "$pi_unnamed_file" <<JSONL
{"type":"session","id":"$PI_UNNAMED_SESSION","timestamp":"$BASE_TS","cwd":"$workspace"}
{"type":"message","id":"pi-unnamed-turn-001","timestamp":"$BASE_TS","message":{"role":"user","content":"$PI_UNNAMED_PROMPT"}}
JSONL

    local now_ms
    now_ms=$(python3 -c 'import time; print(int(time.time() * 1000))')
    local opencode_db="$fixture_home/Library/Application Support/opencode/opencode.db"
    sqlite3 "$opencode_db" <<SQL
CREATE TABLE session_v2(id TEXT PRIMARY KEY, title TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);
CREATE TABLE session_message(id TEXT, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
CREATE TABLE session_part(message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, call_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
CREATE TABLE part(id TEXT, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
INSERT INTO session_v2 VALUES ('$OPENCODE_SESSION', '$OPENCODE_TITLE', '$workspace', $((now_ms - 120000)), $now_ms);
INSERT INTO session_v2 VALUES ('$OPENCODE_UNNAMED_SESSION', NULL, '$workspace', $((now_ms - 118000)), $((now_ms - 118000)));
INSERT INTO session_message VALUES ('msg_open', '$OPENCODE_SESSION', 'idle', 1, $((now_ms - 120000)), $((now_ms - 120000)), '{"outcome":"succeeded"}');
INSERT INTO session_message VALUES ('msg_user', '$OPENCODE_SESSION', 'user', 2, $((now_ms - 119000)), $((now_ms - 119000)), '{"text":"$OPENCODE_PROMPT"}');
INSERT INTO session_message VALUES ('msg_asst', '$OPENCODE_SESSION', 'assistant', 3, $((now_ms - 118500)), $((now_ms - 118500)), '{"text":"$OPENCODE_ASSISTANT_PRIVATE","content":[{"type":"text","text":"$OPENCODE_ASSISTANT_PRIVATE"}]}');
INSERT INTO session_message VALUES ('msg_end', '$OPENCODE_SESSION', 'idle', 4, $((now_ms - 118000)), $((now_ms - 118000)), '{"outcome":"succeeded"}');
INSERT INTO session_part VALUES ('msg_asst', '$OPENCODE_SESSION', 1, 'tool', 'call_opencode_sentinel', $((now_ms - 118500)), $((now_ms - 118500)), '{"name":"shell","state":{"status":"completed","input":{"command":"echo $OPENCODE_TOOL_PRIVATE"},"metadata":{"status":"completed","exit":0},"content":[{"type":"text","text":"$OPENCODE_TOOL_PRIVATE"}]}}');
INSERT INTO session_message VALUES ('msg_u_open', '$OPENCODE_UNNAMED_SESSION', 'idle', 1, $((now_ms - 120000)), $((now_ms - 120000)), '{"outcome":"succeeded"}');
INSERT INTO session_message VALUES ('msg_u_user', '$OPENCODE_UNNAMED_SESSION', 'user', 2, $((now_ms - 119000)), $((now_ms - 119000)), '{"text":"$OPENCODE_UNNAMED_PROMPT"}');
INSERT INTO session_message VALUES ('msg_u_end', '$OPENCODE_UNNAMED_SESSION', 'idle', 3, $((now_ms - 118000)), $((now_ms - 118000)), '{"outcome":"succeeded"}');
SQL

    local kiro_file="$fixture_home/.kiro/sessions/$KIRO_SESSION/messages.jsonl"
    cat > "$kiro_file" <<JSONL
{"id":"$KIRO_TURN","timestamp":"$BASE_TS","payload":{"type":"user","content":"$KIRO_PROMPT"}}
{"id":"kiro-steer-001","timestamp":"2026-11-20T12:00:01Z","payload":{"type":"user","source":"steer","content":"synthetic steering"}}
{"id":"kiro-assistant-sentinel","timestamp":"2026-11-20T12:00:01.100Z","payload":{"type":"assistant","operationType":"Say","content":"$KIRO_ASSISTANT_PRIVATE"}}
{"id":"kiro-tool-call-sentinel","timestamp":"2026-11-20T12:00:01.200Z","payload":{"type":"tool_call","toolCallId":"call_kiro_sentinel","toolName":"run_command","args":{"command":"echo $KIRO_TOOL_PRIVATE"}}}
{"id":"kiro-tool-result-sentinel","timestamp":"2026-11-20T12:00:01.300Z","payload":{"type":"tool_result","toolCallId":"call_kiro_sentinel","success":true,"content":"$KIRO_TOOL_PRIVATE"}}
JSONL
}

write_fixture_config() {
    local state_dir=$1 fixture_home=$2
    mkdir -p "$state_dir"
    jq -n \
        --arg host "$host" --arg catalog "$catalog" \
        --arg codex "$fixture_home/.codex/sessions/2026/11/20/rollout-2026-11-20T12-00-00-shared-session-003.jsonl" \
        --arg claude "$fixture_home/.claude/projects/workspaces-draft-review/11111111-2222-3333-4444-555555555555.jsonl" \
        --arg pi "$fixture_home/.pi/agent/sessions/draft-review/2026-11-20T12-00-00_pi-session-003.jsonl" \
        --arg pi_unnamed "$fixture_home/.pi/agent/sessions/draft-review/2026-11-20T12-00-00_pi-unnamed-003.jsonl" \
        --arg opencode "$fixture_home/Library/Application Support/opencode/opencode.db" \
        --arg kiro "$fixture_home/.kiro/sessions/$KIRO_SESSION/messages.jsonl" '
        {version: 2, plugin_host: $host, plugin_catalog: $catalog, sources: [
          {plugin_id: "example.rust-codex-harness", source_id: "harness.codex", source_root: $codex},
          {plugin_id: "example.rust-claude-harness", source_id: "harness.claude", source_root: $claude},
          {plugin_id: "example.rust-pi-harness", source_id: "harness.pi", source_root: $pi},
          {plugin_id: "example.rust-pi-harness", source_id: "harness.pi.unnamed", source_root: $pi_unnamed},
          {plugin_id: "example.rust-opencode-harness", source_id: "harness.opencode", source_root: $opencode},
          {plugin_id: "example.rust-kiro-harness", source_id: "harness.kiro", source_root: $kiro}
        ]}' > "$state_dir/sources.json"
}

write_cockpit_manifest() {
    local destination=$1 fixture_home=$2 live_flag=$3
    local mutation_source="$fixture_home/.pi/agent/sessions/draft-review/2026-11-20T12-00-00_pi-session-003.jsonl"
    local kiro_source_mode="explicit"
    if [[ $live_flag == live ]]; then kiro_source_mode="live"; fi
    jq -n \
        --arg project_label "draft review – ünïcode" \
        --arg project_source "Native session workspace" \
        --arg mutation_source "$mutation_source" \
        --arg codex_title "$CODEX_TITLE" --arg claude_title "$CLAUDE_TITLE" \
        --arg pi_title "$PI_TITLE" --arg opencode_title "$OPENCODE_TITLE" \
        --arg codex_prompt "$CODEX_PROMPT" --arg claude_prompt "$CLAUDE_PROMPT" \
        --arg pi_prompt "$PI_PROMPT" --arg opencode_prompt "$OPENCODE_PROMPT" \
        --arg kiro_prompt "$KIRO_PROMPT" \
        --arg codex_private_a "$CODEX_ASSISTANT_PRIVATE" --arg codex_private_b "$CODEX_TOOL_PRIVATE" \
        --arg codex_private_c "$CODEX_OPERATION_PRIVATE" \
        --arg claude_private_a "$CLAUDE_ASSISTANT_PRIVATE" --arg claude_private_b "$CLAUDE_TOOL_PRIVATE" \
        --arg pi_private_a "$PI_ASSISTANT_PRIVATE" --arg pi_private_b "$PI_TOOL_PRIVATE" \
        --arg opencode_private_a "$OPENCODE_ASSISTANT_PRIVATE" --arg opencode_private_b "$OPENCODE_TOOL_PRIVATE" \
        --arg kiro_private_a "$KIRO_ASSISTANT_PRIVATE" --arg kiro_private_b "$KIRO_TOOL_PRIVATE" '
        {
          roster_titles: [$codex_title, $claude_title, $pi_title, $opencode_title],
          fallback_titles: ["Kiro session", "Pi session", "OpenCode session"],
          project_label: $project_label,
          project_source: $project_source,
          project: {search: "pi-session-003", title: $pi_title},
          private_sentinels: [
            $codex_private_a, $codex_private_b, $codex_private_c,
            $claude_private_a, $claude_private_b,
            $pi_private_a, $pi_private_b,
            $opencode_private_a, $opencode_private_b,
            $kiro_private_a, $kiro_private_b
          ],
          providers: [
            {provider: "codex", search: "harness.codex", prompt: $codex_prompt,
             private: [$codex_private_a, $codex_private_b, $codex_private_c]},
            {provider: "claude", search: "harness.claude", prompt: $claude_prompt,
             private: [$claude_private_a, $claude_private_b]},
            {provider: "pi", search: "pi-session-003", prompt: $pi_prompt,
             private: [$pi_private_a, $pi_private_b]},
            {provider: "opencode", search: "ses_003p003", prompt: $opencode_prompt,
             private: [$opencode_private_a, $opencode_private_b]},
            {provider: "kiro", search: "sess_003p003", prompt: $kiro_prompt,
             private: [$kiro_private_a, $kiro_private_b]}
          ],
          mutation: {search: "pi-session-003", prompt: $pi_prompt, source_path: $mutation_source,
                     private: [$pi_private_a, $pi_private_b]}
        }' > "$destination"
}

# --- Explicit packaged archive: discovery and collection over bundled adapters ---
full_home="$work/essentials-full-home"
full_state="$work/essentials-full-state"
full_tmp="$work/essentials-full-tmp"
mkdir -p "$full_home" "$full_state" "$full_tmp"
write_fixture_home "$full_home"
write_fixture_config "$full_state" "$full_home"
full_db="$full_state/history.sqlite"
full_config="$full_state/sources.json"
isolated_full=(env -i HOME="$full_home" PATH="$empty_path" TMPDIR="$full_tmp" LANG=C.UTF-8 "$app")

"${isolated_full[@]}" discover --sessions-per-harness 8 > "$full_state/discovered.json"
jq -e --arg host "$host" --arg catalog "$catalog" '
  .version == 2 and .plugin_host == $host and .plugin_catalog == $catalog and
  ([.sources[].plugin_id] | unique) == [
    "example.rust-claude-harness", "example.rust-codex-harness",
    "example.rust-kiro-harness", "example.rust-opencode-harness",
    "example.rust-pi-harness"
  ] and
  ([.sources[] | select(.plugin_id == "example.rust-pi-harness")] | length) == 2
' "$full_state/discovered.json" >/dev/null
passed
"${isolated_full[@]}" collect --config "$full_state/discovered.json" --db "$full_state/discovered.sqlite" > "$full_state/discovered-collect.log"
grep -q 'ACK sent=true' "$full_state/discovered-collect.log"
"${isolated_full[@]}" query --db "$full_state/discovered.sqlite" > "$full_state/discovered-query.json"
assert_no_private_file "$full_state/discovered-query.json"
passed
"${isolated_full[@]}" collect --config "$full_config" --db "$full_db" > "$full_state/collect.log"
grep -q 'ACK sent=true' "$full_state/collect.log"
passed
"${isolated_full[@]}" query --db "$full_db" > "$full_state/query.json"
assert_no_private_file "$full_state/query.json"
for prompt in "$CODEX_PROMPT" "$CLAUDE_PROMPT" "$PI_PROMPT" "$PI_UNNAMED_PROMPT" \
    "$OPENCODE_PROMPT" "$OPENCODE_UNNAMED_PROMPT" "$KIRO_PROMPT"; do
    assert_file_absent_text "$full_state/query.json" "$prompt"
done
cp "$full_state/query.json" "$full_state/query-before-mutation.json"
passed

# --- Doctor reports the compiled Mac Essentials capabilities and read-only inventory ---
# The explicit archive config uses the per-file source roots emitted by discover;
# doctor's provider directory-root checks report those entries as blocking (D-012
# scope). The healthy overall doctor result is asserted against the live follow
# config below. Both reports must expose the compiled capabilities and stay private.
doctor_status=0
"${isolated_full[@]}" doctor --json --db "$full_db" > "$full_state/doctor.json" || doctor_status=$?
if ((doctor_status != 0 && doctor_status != 1)); then
    echo "Doctor JSON report failed unexpectedly: exit $doctor_status" >&2
    exit 1
fi
assert_no_private_file "$full_state/doctor.json"
jq -e --arg version "$version_number" '
  .schema_version == 1 and
  ([.checks[] | select(.id == "platform")][0] | .status == "available" and .detail == "macos") and
  ([.checks[] | select(.id == "architecture")][0] | .status == "available" and .detail == "aarch64") and
  ([.checks[] | select(.id == "binary")][0] | .status == "available" and .detail == ("agenturm " + $version)) and
  ([.checks[] | select(.id == "capability.prompt_history")][0] |
    .status == "available" and
    .detail == "verified local prompt history is compiled for this platform") and
  ([.checks[] | select(.id == "capability.native_names")][0] |
    .status == "available" and
    .detail == "native roster name and project enrichment is compiled for this platform") and
  ([.checks[] | select(.id == "config")][0].status == "available") and
  ([.checks[] | select(.id == "plugin_catalog")][0].status == "available") and
  ([.checks[] | select(.id == "plugin_host")][0].status == "available") and
  ([.checks[] | select(.id == "history_store")][0].status == "available") and
  ([.checks[] | select(.id == "history_sessions")][0].status == "available") and
  ([.checks[] | select(.id == "recorded_sources")][0].status == "available")
' --arg version "$version_number" "$full_state/doctor.json" >/dev/null
if grep -Fq -- "$full_home" "$full_state/doctor.json"; then
    echo "Doctor output leaked the isolated HOME path" >&2
    exit 1
fi
passed
doctor_status=0
"${isolated_full[@]}" doctor --db "$full_db" > "$full_state/doctor.txt" || doctor_status=$?
if ((doctor_status != 0 && doctor_status != 1)); then
    echo "Doctor human report failed unexpectedly: exit $doctor_status" >&2
    exit 1
fi
grep -q '^Agenturm doctor:' "$full_state/doctor.txt"
grep -q '^\[available\] capability.prompt_history:' "$full_state/doctor.txt"
grep -q '^\[available\] capability.native_names:' "$full_state/doctor.txt"
assert_no_private_file "$full_state/doctor.txt"
if grep -Fq -- "$full_home" "$full_state/doctor.txt"; then
    echo "Doctor human output leaked the isolated HOME path" >&2
    exit 1
fi
passed

# --- Prompt list/reveal for every provider and unnamed sessions; grant-free ---
check_prompt() {
    local source_id=$1 session_id=$2 prompt=$3
    local slug="$source_id-$session_id"
    local list="$full_state/content-list-$slug.json"
    local preview="$full_state/content-preview-$slug.json"
    "${isolated_full[@]}" content revoke --db "$full_db" --source-id "$source_id" > "$full_state/revoke-$slug.txt"
    grep -q 'revoked' "$full_state/revoke-$slug.txt"
    "${isolated_full[@]}" content list --db "$full_db" --config "$full_config" \
        --source-id "$source_id" --session-id "$session_id" > "$list"
    assert_no_private_file "$list"
    assert_text_absent_file "$prompt" "$list"
    jq -e '
      type == "array" and length == 1 and
      (.[0].event_id | type == "string") and
      (.[0].revision | type == "number")
    ' "$list" >/dev/null
    local event revision
    event=$(jq -r '.[0].event_id' "$list")
    revision=$(jq -r '.[0].revision' "$list")
    "${isolated_full[@]}" content preview --db "$full_db" --config "$full_config" \
        --source-id "$source_id" --session-id "$session_id" \
        --event-id "$event" --revision "$revision" > "$preview"
    assert_no_private_file "$preview"
    jq -e --arg expected "$prompt" '. == $expected' "$preview" >/dev/null
    passed
}
check_prompt "harness.codex" "$CODEX_SESSION" "$CODEX_PROMPT"
check_prompt "harness.claude" "$CLAUDE_SESSION" "$CLAUDE_PROMPT"
check_prompt "harness.pi" "$PI_SESSION" "$PI_PROMPT"
check_prompt "harness.pi.unnamed" "$PI_UNNAMED_SESSION" "$PI_UNNAMED_PROMPT"
check_prompt "harness.opencode" "$OPENCODE_SESSION" "$OPENCODE_PROMPT"
check_prompt "harness.opencode" "$OPENCODE_UNNAMED_SESSION" "$OPENCODE_UNNAMED_PROMPT"
check_prompt "harness.kiro" "$KIRO_SESSION" "$KIRO_PROMPT"
passed
# Duplicate session IDs stay source-scoped: Claude cannot use Codex's event.
codex_event=$(jq -r '.[0].event_id' "$full_state/content-list-harness.codex-$CODEX_SESSION.json")
codex_revision=$(jq -r '.[0].revision' "$full_state/content-list-harness.codex-$CODEX_SESSION.json")
if "${isolated_full[@]}" content preview --db "$full_db" --config "$full_config" \
    --source-id "harness.claude" --session-id "$CLAUDE_SESSION" \
    --event-id "$codex_event" --revision "$codex_revision" \
    > "$full_state/wrong-owner.out" 2> "$full_state/wrong-owner.err"; then
    echo "Cross-source prompt preview unexpectedly succeeded" >&2
    exit 1
fi
[[ ! -s "$full_state/wrong-owner.out" ]]
grep -q 'selected revision is unavailable' "$full_state/wrong-owner.err"
assert_no_private_file "$full_state/wrong-owner.err"
passed

# No implicit private-operation permission: privileged preview stays denied
# without its own approval; an explicit source-scoped grant reveals only the
# exact proven occurrence and revocation denies it again.
if "${isolated_full[@]}" content preview --kind codex.mcp_payload --db "$full_db" --config "$full_config" \
    --source-id "harness.codex" --session-id "$CODEX_SESSION" --turn-id "$CODEX_TURN" \
    --operation-id "operation-private" --event-id "event-private" --revision 0 \
    > "$full_state/private-op.out" 2> "$full_state/private-op.err"; then
    echo "Private operation preview succeeded without approval" >&2
    exit 1
fi
[[ ! -s "$full_state/private-op.out" ]]
grep -Eqi 'requires approval|approval for the current source' "$full_state/private-op.err"
assert_no_private_file "$full_state/private-op.out"
assert_no_private_file "$full_state/private-op.err"
"${isolated_full[@]}" content grant --kind codex.mcp_payload --db "$full_db" --config "$full_config" \
    --source-id "harness.codex" \
    > "$full_state/grant.out" 2> "$full_state/grant.err"
grep -q 'Approved Codex MCP payload preview for this source' "$full_state/grant.out"
assert_no_private_file "$full_state/grant.out"
assert_no_private_file "$full_state/grant.err"
codex_operation_event=$(jq -r '
  .observations[]
  | select(.observation.kind == "mcp_call" and .observation.tool == "alpha")
  | .event_id
' "$full_state/query.json")
codex_operation_id=$(jq -r '
  .observations[]
  | select(.observation.kind == "mcp_call" and .observation.tool == "alpha")
  | .identity.operation_id
' "$full_state/query.json")
[[ -n "$codex_operation_event" && -n "$codex_operation_id" ]]
if "${isolated_full[@]}" content preview --kind codex.mcp_payload --db "$full_db" --config "$full_config" \
    --source-id "harness.codex" --session-id "$CODEX_SESSION" --turn-id "$CODEX_TURN" \
    --operation-id "operation-private" --event-id "event-private" --revision 0 \
    > "$full_state/private-op-unverified.out" 2> "$full_state/private-op-unverified.err"; then
    echo "Private operation preview accepted an unverified occurrence" >&2
    exit 1
fi
[[ ! -s "$full_state/private-op-unverified.out" ]]
grep -Eqi 'no verified payload' "$full_state/private-op-unverified.err"
assert_no_private_file "$full_state/private-op-unverified.out"
assert_no_private_file "$full_state/private-op-unverified.err"
"${isolated_full[@]}" content preview --kind codex.mcp_payload --db "$full_db" --config "$full_config" \
    --source-id "harness.codex" --session-id "$CODEX_SESSION" --turn-id "$CODEX_TURN" \
    --operation-id "$codex_operation_id" --event-id "$codex_operation_event" --revision 0 \
    > "$full_state/private-op-verified.out" 2> "$full_state/private-op-verified.err"
jq -e --arg expected "$CODEX_OPERATION_PRIVATE" '
  . == {"arguments":{"query":$expected},"result":{"content":$expected}}
' "$full_state/private-op-verified.out" >/dev/null
assert_no_private_file "$full_state/private-op-verified.err"
rm -f "$full_state/private-op-verified.out"
"${isolated_full[@]}" content revoke --kind codex.mcp_payload --db "$full_db" \
    --source-id "harness.codex" > "$full_state/private-op-revoke.out" 2> "$full_state/private-op-revoke.err"
grep -q 'Codex MCP payload preview approval is revoked' "$full_state/private-op-revoke.out"
assert_no_private_file "$full_state/private-op-revoke.out"
assert_no_private_file "$full_state/private-op-revoke.err"
if "${isolated_full[@]}" content preview --kind codex.mcp_payload --db "$full_db" --config "$full_config" \
    --source-id "harness.codex" --session-id "$CODEX_SESSION" --turn-id "$CODEX_TURN" \
    --operation-id "$codex_operation_id" --event-id "$codex_operation_event" --revision 0 \
    > "$full_state/private-op-revoked.out" 2> "$full_state/private-op-revoked.err"; then
    echo "Private operation preview succeeded after revocation" >&2
    exit 1
fi
[[ ! -s "$full_state/private-op-revoked.out" ]]
grep -Eqi 'requires approval|approval for the current source' "$full_state/private-op-revoked.err"
assert_no_private_file "$full_state/private-op-revoked.out"
assert_no_private_file "$full_state/private-op-revoked.err"
passed

# --- Packaged default decision Home on saved history ---
write_cockpit_manifest "$full_state/cockpit.json" "$full_home" explicit
python3 "$cockpit_helper" home \
    --manifest "$full_state/cockpit.json" --binary "$app" --home "$full_home" \
    --empty-path "$empty_path" --tmpdir "$full_tmp" --db "$full_db" \
    --width 160 --height 44
passed

# --- Packaged explicit classic cockpit: names/project, prompt evidence, mutation refusal ---
python3 "$cockpit_helper" full \
    --manifest "$full_state/cockpit.json" --binary "$app" --home "$full_home" \
    --empty-path "$empty_path" --tmpdir "$full_tmp" --db "$full_db" \
    --width 160 --height 44
passed
# After the cockpit replaced then removed the Pi source, CLI proof reads must refuse.
if "${isolated_full[@]}" content list --db "$full_db" --config "$full_config" \
    --source-id "harness.pi" --session-id "$PI_SESSION" \
    > "$full_state/mutated-list.out" 2> "$full_state/mutated-list.err"; then
    echo "Mutated source was still listed" >&2
    exit 1
fi
[[ ! -s "$full_state/mutated-list.out" ]]
grep -Eqi 'prompt source changed|cannot open|unavailable|no longer matches' "$full_state/mutated-list.err"
assert_no_private_file "$full_state/mutated-list.err"
pi_event=$(jq -r '.[0].event_id' "$full_state/content-list-harness.pi-$PI_SESSION.json")
pi_revision=$(jq -r '.[0].revision' "$full_state/content-list-harness.pi-$PI_SESSION.json")
if "${isolated_full[@]}" content preview --db "$full_db" --config "$full_config" \
    --source-id "harness.pi" --session-id "$PI_SESSION" \
    --event-id "$pi_event" --revision "$pi_revision" \
    > "$full_state/mutated-preview.out" 2> "$full_state/mutated-preview.err"; then
    echo "Mutated source still revealed a prompt" >&2
    exit 1
fi
[[ ! -s "$full_state/mutated-preview.out" ]]
grep -Eqi 'prompt source changed|cannot open|unavailable|no longer matches' "$full_state/mutated-preview.err"
assert_no_private_file "$full_state/mutated-preview.err"
"${isolated_full[@]}" query --db "$full_db" > "$full_state/query-after-mutation.json"
cmp "$full_state/query-before-mutation.json" "$full_state/query-after-mutation.json"
passed

# --- Packaged live cockpit startup: bundled discovery, collection and evidence ---
live_home="$work/essentials-live-home"
live_state="$work/essentials-live-state"
live_tmp="$work/essentials-live-tmp"
mkdir -p "$live_home" "$live_state" "$live_tmp"
write_fixture_home "$live_home"
write_cockpit_manifest "$live_state/cockpit.json" "$live_home" live
python3 "$cockpit_helper" live \
    --manifest "$live_state/cockpit.json" --binary "$app" --home "$live_home" \
    --empty-path "$empty_path" --tmpdir "$live_tmp" --width 160 --height 44
passed
live_agent_state="$live_home/Library/Application Support/Agenturm/Rust"
[[ -f "$live_agent_state/history.sqlite" && -f "$live_agent_state/.cockpit-sources.json" ]] || {
    echo "Live cockpit did not create isolated history and discovery config" >&2
    exit 1
}
jq -e --arg host "$host" --arg catalog "$catalog" '
  .version == 2 and .plugin_host == $host and .plugin_catalog == $catalog and
  (.follow.sessions_per_harness | type == "number" and . >= 1) and
  ([.follow.targets[].plugin_id] | unique) == [
    "example.rust-claude-harness", "example.rust-codex-harness",
    "example.rust-kiro-harness", "example.rust-opencode-harness",
    "example.rust-pi-harness"
  ]
' "$live_agent_state/.cockpit-sources.json" >/dev/null
isolated_live=(env -i HOME="$live_home" PATH="$empty_path" TMPDIR="$live_tmp" LANG=C.UTF-8 "$app")
"${isolated_live[@]}" query --db "$live_agent_state/history.sqlite" > "$live_state/query.json"
assert_no_private_file "$live_state/query.json"
"${isolated_live[@]}" doctor --json --config "$live_agent_state/.cockpit-sources.json" \
    --db "$live_agent_state/history.sqlite" > "$live_state/doctor.json"
assert_no_private_file "$live_state/doctor.json"
if grep -Fq -- "$live_home" "$live_state/doctor.json"; then
    echo "Live doctor output leaked the isolated HOME path" >&2
    exit 1
fi
jq -e '
  .schema_version == 1 and .overall == "ok" and .exit_code == 0 and
  ([.checks[] | select(.id == "capability.prompt_history")][0] | .status == "available" and .detail == "verified local prompt history is compiled for this platform") and
  ([.checks[] | select(.id == "capability.native_names")][0] | .status == "available" and .detail == "native roster name and project enrichment is compiled for this platform") and
  ([.checks[] | select(.id | startswith("source."))] | length) >= 5 and
  ([.checks[] | select(.id | startswith("source.")) | select(.status != "available")] | length) == 0 and
  ([.checks[] | select(.id == "history_store")][0].status == "available") and
  ([.checks[] | select(.id == "history_sessions")][0].status == "available") and
  ([.checks[] | select(.id == "recorded_sources")][0].status == "available")
' "$live_state/doctor.json" >/dev/null
"${isolated_live[@]}" doctor --config "$live_agent_state/.cockpit-sources.json" \
    --db "$live_agent_state/history.sqlite" > "$live_state/doctor.txt"
grep -q '^Agenturm doctor: ok$' "$live_state/doctor.txt"
grep -q '^\[available\] capability.prompt_history:' "$live_state/doctor.txt"
grep -q '^\[available\] capability.native_names:' "$live_state/doctor.txt"
assert_no_private_file "$live_state/doctor.txt"
passed

# --- 101-prompt Pi fixture: CLI list/reveal and cockpit pagination (100 then 101) ---
prompts_home="$work/essentials-101-home"
prompts_state="$work/essentials-101-state"
prompts_tmp="$work/essentials-101-tmp"
mkdir -p "$prompts_home" "$prompts_state" "$prompts_tmp" "$prompts_home/.pi/agent/sessions/one-hundred-one"
PI101_ASSISTANT_PRIVATE="PI101_ASSISTANT_PRIVATE_4d2a"
PI101_TOOL_PRIVATE="PI101_TOOL_PRIVATE_9f6c"
private_sentinels+=("$PI101_ASSISTANT_PRIVATE" "$PI101_TOOL_PRIVATE")
p101_file="$prompts_home/.pi/agent/sessions/one-hundred-one/101.jsonl"
{
    printf '{"type":"session","id":"pi-session-003","timestamp":"2026-11-20T12:00:00Z"}\n'
    printf '{"type":"session_info","sessionId":"pi-session-003","name":"Pi explicit title"}\n'
    for ((index = 0; index < 101; index++)); do
        effective=$index
        if ((index == 51)); then effective=50; fi
        printf '{"type":"message","id":"prompt-%03d","timestamp":"2026-11-20T12:%02d:%02dZ","message":{"role":"user","content":"synthetic prompt %03d"}}\n' \
            "$index" "$((effective / 60))" "$((effective % 60))" "$index"
    done
    printf '{"type":"message","id":"pi-101-assistant-sentinel","timestamp":"2026-11-20T12:02:00Z","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"%s"}]}}\n' "$PI101_ASSISTANT_PRIVATE"
    printf '{"type":"message","id":"pi-101-tool-result-sentinel","timestamp":"2026-11-20T12:02:01Z","message":{"role":"toolResult","toolCallId":"pi-tool-sentinel","toolName":"read","isError":false,"content":"%s"}}\n' "$PI101_TOOL_PRIVATE"
} > "$p101_file"
jq -n --arg host "$host" --arg catalog "$catalog" --arg source "$p101_file" '
  {version: 2, plugin_host: $host, plugin_catalog: $catalog, sources: [
    {plugin_id: "example.rust-pi-harness", source_id: "harness.pi", source_root: $source}
  ]}' > "$prompts_state/sources.json"
p101_db="$prompts_state/history.sqlite"
p101_config="$prompts_state/sources.json"
isolated_prompts=(env -i HOME="$prompts_home" PATH="$empty_path" TMPDIR="$prompts_tmp" LANG=C.UTF-8 "$app")
"${isolated_prompts[@]}" collect --config "$p101_config" --db "$p101_db" > "$prompts_state/collect.log"
grep -q 'ACK sent=true' "$prompts_state/collect.log"
"${isolated_prompts[@]}" content list --db "$p101_db" --config "$p101_config" \
    --source-id "harness.pi" --session-id "pi-session-003" > "$prompts_state/list.json"
assert_no_private_file "$prompts_state/list.json"
assert_text_absent_file "synthetic prompt 000" "$prompts_state/list.json"
jq -e '
  length == 101 and
  ([.[].event_id] | unique | length) == 101 and
  (.[0].turn_id == "prompt-000") and
  (.[100].turn_id == "prompt-100") and
  ([.[].turn_id] | sort) == ([range(0; 101) |
    "prompt-" + (tostring | if length == 1 then "00" + . elif length == 2 then "0" + . else . end)] | sort) and
  ([.[50].turn_id, .[51].turn_id] | sort) == ["prompt-050", "prompt-051"] and
  (. as $a | all(range(0; 100); $a[.].observed_at_unix_ns <= $a[. + 1].observed_at_unix_ns))
' "$prompts_state/list.json" >/dev/null
passed
show_p101() {
    local position=$1 expected=$2
    local event revision
    event=$(jq -r --argjson p "$position" '.[$p].event_id' "$prompts_state/list.json")
    revision=$(jq -r --argjson p "$position" '.[$p].revision' "$prompts_state/list.json")
    "${isolated_prompts[@]}" content preview --db "$p101_db" --config "$p101_config" \
        --source-id "harness.pi" --session-id "pi-session-003" \
        --event-id "$event" --revision "$revision" > "$prompts_state/preview-$position.json"
    assert_no_private_file "$prompts_state/preview-$position.json"
    jq -e --arg expected "$expected" '. == $expected' "$prompts_state/preview-$position.json" >/dev/null
    passed
}
show_p101 100 "synthetic prompt 100"
show_p101 50 "synthetic prompt 050"
show_p101 0 "synthetic prompt 000"
jq -n --arg a "$PI101_ASSISTANT_PRIVATE" --arg b "$PI101_TOOL_PRIVATE" '
  {title: "Pi explicit title", oldest: "synthetic prompt 000", private_sentinels: [$a, $b]}
' > "$prompts_state/cockpit.json"
python3 "$cockpit_helper" prompts101 \
    --manifest "$prompts_state/cockpit.json" --binary "$app" --home "$prompts_home" \
    --empty-path "$empty_path" --tmpdir "$prompts_tmp" --db "$p101_db" \
    --width 132 --height 38
passed

# --- Local calendar boundary: Today count follows the process timezone ---
time_home="$work/essentials-time-home"
time_state="$work/essentials-time-state"
time_tmp="$work/essentials-time-tmp"
mkdir -p "$time_home" "$time_state" "$time_tmp"
time_meta="$time_state/time.json"
python3 "$cockpit_helper" time-fixture --home "$time_home" --tz "America/Los_Angeles" > "$time_meta"
time_tz=$(jq -r '.timezone' "$time_meta")
time_utc_expected=$(jq -r '.utc_expected_today' "$time_meta")
time_boundary_source=$(jq -r '.boundary_source' "$time_meta")
time_before_source=$(jq -r '.before_source' "$time_meta")
time_boundary_name=$(jq -r '.boundary_name' "$time_meta")
time_before_name=$(jq -r '.before_name' "$time_meta")
jq -n --arg host "$host" --arg catalog "$catalog" \
    --arg boundary "$time_boundary_source" --arg before "$time_before_source" '
  {version: 2, plugin_host: $host, plugin_catalog: $catalog, sources: [
    {plugin_id: "example.rust-pi-harness", source_id: "harness.pi.boundary", source_root: $boundary},
    {plugin_id: "example.rust-pi-harness", source_id: "harness.pi.before", source_root: $before}
  ]}' > "$time_state/sources.json"
time_db="$time_state/history.sqlite"
time_config="$time_state/sources.json"
isolated_time=(env -i HOME="$time_home" PATH="$empty_path" TMPDIR="$time_tmp" LANG=C.UTF-8 "$app")
"${isolated_time[@]}" collect --config "$time_config" --db "$time_db" > "$time_state/collect.log"
grep -q 'ACK sent=true' "$time_state/collect.log"
jq -n --arg tz "$time_tz" --argjson utc "$time_utc_expected" \
    --arg boundary "$time_boundary_name" --arg before "$time_before_name" '
  {timezone: $tz, utc_expected_today: $utc, boundary_name: $boundary, before_name: $before,
   private_sentinels: []}' > "$time_state/cockpit.json"
python3 "$cockpit_helper" local-time \
    --manifest "$time_state/cockpit.json" --binary "$app" --home "$time_home" \
    --empty-path "$empty_path" --tmpdir "$time_tmp" --db "$time_db" \
    --timezone "$time_tz" --utc-expected-today "$time_utc_expected" \
    --width 120 --height 36
passed

if [[ -n ${AGENTURM_MACOS_QUALIFICATION_OUTPUT:-} ]]; then
    mkdir -p "$(dirname "$AGENTURM_MACOS_QUALIFICATION_OUTPUT")"
    cat > "$AGENTURM_MACOS_QUALIFICATION_OUTPUT" <<EOF
version=$version
archive_name=$name
archive_sha256=$archive_sha
verifier_checks=$checks
platform=$(uname -s)
architecture=$(uname -m)
tested_sha=${AGENTURM_TESTED_SHA:-}
runner_url=${AGENTURM_RUNNER_URL:-}
decision_home_smoke=passed
explicit_entry_path=passed
live_entry_path=passed
doctor_capabilities=prompt_history,native_names
pagination_101=passed
local_calendar_boundary=passed
source_mutation_refusal=passed
private_sentinel_absence=passed
private_operation_denial=passed
EOF
fi

printf 'Verified native Apple Silicon candidate %s: isolated CLI, discovery and collection, doctor, five-provider prompts, 101-prompt pagination, live cockpit, local calendar date, source mutation refusal, reopen and backup (%d checks); archive sha256 %s\n' \
    "$version" "$checks" "$archive_sha"
