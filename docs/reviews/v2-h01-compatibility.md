# H01 Synthetic Sixth-Provider Compatibility and Proof Limits

**Task:** `agenturm-acy.8.1.5`
**Base:** `a8fdbc9c9ddaf8ada07c9ff78740e098f931db84` (PR #673)
**Scope:** configured generic content sources and their prompt proof; no host, store, domain, CLI or TUI provider-name branches

## Compatibility decision

A configured plugin that is not one of the five bundled prompt providers
(`Pi`, `Codex`, `Claude`, `Kiro`, `OpenCode`) is registered through the typed
content-provider registry as `Generic`. Its source member is
`<source_root>/source.txt`; `source.txt` is read as plain UTF-8 and does not
need the native JSONL framing of the bundled providers. A registry that was
not derived from the configured source catalog remains bundled-only and rejects
generic sources exactly as before (`Prompt preview requires a supported pinned
source`). Config parsing, pin/artifact checks, freshness checks and source-root
containment remain in their existing owners; the generic contract does not
invent credentials filtering or native provider parsing.

The existing five provider contracts, their `.jsonl` source paths, native
parsing, proof rules and operation-detail kinds are unchanged. Generic content
adds only prompt preview and storage grant scope `generic.user_text`; it does
not add native edit, command, MCP or telemetry operation-detail kinds.

## Store schema 35 compatibility

The legacy history schema remains version 35 (`Store` `SCHEMA_VERSION = 35`),
and the separate v2 candidate schema remains version 36 / source schema 35.
No history rows are migrated.

A fresh schema-35 database creates `agenturm_content_grants` with
`generic.user_text` admitted by its `kind` CHECK constraint. Databases created
before this change have the same version and marker but the older CHECK
constraint without `generic.user_text`. On the first writable `Store::open`,
the store inspects `sqlite_schema`; if the table SQL lacks `generic.user_text`
it rebuilds that one constraint in place through the existing
`migrate_grant_schema` path, copying every existing grant row (including native
prompts and metadata grants) and validating the marked shape before commit.
The rebuild is idempotent and uses one immediate transaction. Read-only opens
never rewrite the database and cannot grant content; an old binary opening a
rebuilt file still sees schema 35, but cannot grant `generic.user_text` on an
upgraded table unless it understands that kind. Callers should keep a backup
before rolling back across that boundary. `docs/install.md` records the
upgrade behavior.

Fresh-format `create_fresh_v5_schema` continues to refuse a populated grant
table; this is the compact fresh-only path and is not used to upgrade legacy
stores.

## Generic prompt proof: exact limits and guarantees

Generic prompt proof is deliberately narrower than the bundled native
providers:

- **Presence:** generic evidence must contain exactly one committed user
  message in the selected session/worker scope. No user messages returns an
  empty `list` and `reveal` returns `selected revision is unavailable in the
  current source commit`. More than one user message makes `list` fail with
  `Generic prompt preview requires one committed user message`; revealing an
  exact selected event still succeeds when that selected event resolves to
  exactly one evidence row, even if the scope contains multiple messages.
- **Bounds:** the file is read with a bound of `MAX_TEXT_BYTES + 1`, where
  `MAX_TEXT_BYTES = 2048` bytes. Files larger than 2048 UTF-8 bytes, empty
  files, files that become empty after sanitization, and invalid UTF-8 fail
  with `Content is unavailable within the preview text limit`. Exactly 2048
  valid bytes are accepted.
- **Sanitization:** `bounded_local_prompt` removes C0/C1 control characters and
  the bidi/line-separator controls U+061C, U+200E, U+200F, U+2028..U+202E and
  U+2066..U+2069, while retaining newlines and tabs. It does not heuristically
  withhold credential-looking text, so a configured generic prompt may contain
  text that a tool-payload preview would reject. That is intentional: this is
  local user-authored prompt text, not a native tool payload.
- **Freshness:** proof builds a current source stamp from the current file and
  checks that the stamp remains self-consistent with file identity and
  metadata during open, read and recheck, and that the file currently exists
  and passes the bound/sanitization/UTF-8 rules. It does not compare the
  current file or stamp against evidence recorded at observation time, and it
  does not bind current file bytes to a prior committed cursor, native
  checkpoint or per-event header. Mutating `source.txt` without re-committing
  the observation can therefore change what a later
  `reveal`/`with_verified_prompt` returns as long as current-stamp
  self-consistency still passes; tests explicitly document that prior-commit
  file changes are not detected as stale bytes. Treat the source file as
  mutable local state, not immutable historical evidence.
- **Native proof boundaries:** `verified_prefix` rejects generic sources with
  the source-changed error because there is no native cursor prefix proof.
  `verify_additional_checkpoint` only applies the OpenCode native checkpoint;
  generic proof has no provider-specific cursor checkpoint. Generic prompt
  reads also do not require a `ContentGrant` (the existing prompt surface is
  intentionally ungranted); grant/revoke checks apply to store grant scopes
  and operation details, not to prompt preview itself.

## Evidence

Focused tests added with this change:

- `agenturm-store`: `pre_generic_schema35_grants_upgrade_in_place_and_keep_prior_approvals`
  constructs the exact pre-generic narrow CHECK table with an existing native
  approval, opens it read-only first and asserts the schema SQL still lacks
  `generic.user_text`, the existing approval is unchanged and the database
  bytes are unchanged, then opens the writable store, verifies the old grant
  survives, grants/revokes `GenericUserText`, checks the widened CHECK, and
  reopens without losing prior state.
- `agenturm-content`: `registered_generic_provider_lists_reveals_and_revokes_through_registry`
  and `generic_prompt_bounds_encoding_evidence_and_prior_commit_changes_are_explicit`
  cover registry deny/allow, >2048 bytes, 2048-byte acceptance, empty and
  control-only text, invalid UTF-8, no/multiple messages, reveal exact event,
  control sanitization, and prior-commit file mutation visibility.
- `agenturm-storage-service`: `configured_generic_source_lists_discloses_and_verifies_through_broker`
  exercises the configured private source through broker list/disclose and
  verified-prompt delivery.
- `agenturm-app`: `configured_generic_source_previews_binds_grants_and_revokes`
  exercises configured catalog/source registration, list, reveal, grant binding
  and revocation; `configured_generic_source_investigates_and_reveals_without_bundled_denial`
  exercises the CLI investigate proof path through the configured registry.
