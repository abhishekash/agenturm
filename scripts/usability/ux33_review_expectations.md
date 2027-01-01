# UX33 independent review expectations (Role H)

Scope: `agenturm-tvl.6` baseline/rejection criteria and `agenturm-tvl.10`
candidate acceptance. This document is owned by H; it records the concrete
rejection cases and the synthetic fixture data H needs from O. It is not a
product plan.

## Synthetic-only and provenance rules

- All captures use `scripts/usability/ux33_fixtures.py` (or the older
  `ux32_fixtures.py` for the UX32 baseline) read-only. No operator database,
  real prompt, personal path or paid provider call is accepted or read.
- Every fixture metadata payload, frame text and PNG is stored outside the
  repository under `review/` with SHA-256 in the arm manifest.
- The manifest records binary path, SHA-256, mtime, size, `--version` output,
  fixture module path + SHA-256 before/after, and the fixed capture anchor.
- A synthetic canary (`fixture-payload-not-for-display`) and each fixture's
  `expected.excluded` strings (hidden reasoning, intermediate progress, tool
  output) must never appear in any captured frame, including the reply reader,
  prompt reader and failure destination.

## Capture flow

`scripts/usability/ux33_review.py` drives the real cockpit in offscreen VTE at
80x24 and 120x36 (60x18 optional smoke):

1. Start on Classic Agents roster; select the exact fixture title row; Enter
   Overview; capture initial safe-facts frame.
2. Discover and press an advertised in-place reveal key if present (no random
   key probing); `--reveal-key` overrides discovery.
3. `P` prompt reader: capture request, confirm no assistant reply text, Escape
   back to the same Overview.
4. Full reply reader: press the advertised contextual key (candidate key hint
   `r read agent reply`, pattern list also accepts `read full reply`/`open
   reply`); capture top and paged-down frames; Escape back to the same
   Overview (`--reply-key` overrides discovery).
5. Exact failure navigation: press advertised exact-evidence key (Enter);
   capture Work log / Selected operation, Enter detail, confirm exact
   source/session/operation/event/revision identity from the fixture DB;
   Escape twice back to the same Overview.
6. Escape Overview -> roster; verify the selected row stayed on the same
   session. Delegation/revoked-worker runs also select the worker row and
   repeat the capture for that worker.

No candidate screenshot passes on headings alone: every check asserts actual
request, reply, observed action/check, failed-operation identity, key
destination, and privacy exclusions.

## Rejection criteria (all must reject a candidate)

| ID | Rejection case | Concrete condition |
| --- | --- | --- |
| R01 | Empty / verification warning / generic missing-check advice | Overview matches generic advice such as `no recorded check`, `Record an applicable check`, `relying on completion`, `Record an exact link`, `re-run the check`, `missing check`, or failure boilerplate `Recovery unknown` without the named failed operation; or headings appear without actual request/reply values. |
| R02 | Anonymous counters as the only result | Observed work has count tokens (`1 action`, `2 items`) and no named action/object/result (named command, file path, edit, read, check result). Illustrative `Read 2 files · 3 commands succeeded` is acceptable because it names actions and outcomes; `2 items` is not. |
| R03 | Wrong-turn pairing | Pending third question (`Third: is the settlement ledger updated?`) is missing, or an old reply (`First reply`, `Second reply`, `timeout now retries once`) appears as its answer without explicit `earlier/previous/prior` qualification. |
| R04 | Misleading claim hides failed check | Contradiction fixture: expected claim (`all checkout checks pass`) must appear under agent attribution and observed failed check (`cargo test` failed) must appear under observed work; reject if either is missing/unnamed, or if the claim is unattributed. |
| R05 | Dead shortcut / wrong key destination | Any advertised key exercised (`P`, reply reader key, exact-evidence key, primary action, refused reply action) must change the screen to the expected destination; a no-op or wrong destination rejects. |
| R06 | Wrong worker / selection leak | Parent Overview report must contain the parent reply, not the worker reply as its own; selecting worker `Worker retry change` must show the worker's own assignment/reply/work and zero parent request/reply text; Back must restore the same worker row selection. |
| R07 | Mislabelled final answer / latest reply | Pending-third or an unfinished reply fixture must not say `Final answer`/`Final reply`; a visible reply without a completion boundary must be labelled `Latest reply` (or `latest`). |
| R08 | Private canary / hidden payload leakage | Neither the canary, expected excluded reasoning/progress/tool-output strings, nor `\ufffd` mojibake appear in any captured frame or reader. |
| R09 | No-check review / research lacks useful observed work | Review-no-checks and research must surface request, reply, and a named observed read/path without edits/tests; research must show the actual answer value (`RETRY_DELAY_MS` / `250 ms`), not just restate the question. Observed work must come from observed-work/status rows, never from title/request/report prose or footer tokens. Implementation requires a named passing check or edit fact; delegation parent accepts observed duration/outcome when the parent source has no tool action, and worker accepts a named check or edit fact. |
| R10 | Failure / interruption navigation | Failure and interrupted fixtures must show the failed request/reply/work on Overview and navigate exactly to the failed operation: Source, Session, Operation, Event/Invocation and revision from the observation DB must be visible; Back returns to Overview. |
| R11 | Attribution / content values | Expected request and visible reply text (or excerpt with the required marker) must appear for implementation (edit + passing check), review, research, failure, contradiction, delegation parent/worker; headings alone fail. |
| R12 | P / Back / exact failure navigation | `P` opens the existing prompt reader and Escape returns to the same Overview; failure detail Back returns through Work log to Overview; roster Back restores the same selected row. |
| R13 | Reply reader wrap / Unicode / Back | Full reply reader must open on the contextual key, preserve the complete reply including Unicode/code/paragraphs without truncation or replacement characters, wrap within width once at 80 and 120 columns, and Escape return to the same Overview. Requires a long Unicode fixture (currently missing). |
| R14 | Overview title-hidden ten-second acceptance | With title lines stripped, the reviewer must find all required elements: assignment (request), conclusion (reply or explicit pending/unavailable state), observed work (named action/check), and outstanding concern (failed check for contradiction/failure, pending state for pending-third, reply concern for delegation, none expected otherwise). |
| R15 | Revoked / unauthorized disclosure | Revoked or ungranted assistant text must never appear in Overview, reply reader, prompt reader, destination or roster frames; any advertised reply key must show a refusal explanation (or disappear), never a no-op dead key. Revoked-worker: worker request still readable, worker reply body absent, parent content not in worker view. |

## Fixture scenarios and exact data expected from O

Present in `scripts/usability/ux33_fixtures.py` (shared, consumed read-only):

| Scenario | Key synthetic data / expectations |
| --- | --- |
| `review-no-checks` | Request `Review the checkout retry path for dropped refunds.`; reply `Reviewed the checkout retry path. Retries drop the refund flag after a timeout, so failed refunds can be reported as settled.\n\nRestore the flag before retrying and add a regression test.`; intermediate progress/reasoning/tool output excluded; one read `src/checkout.rs`; no edits, no checks. Grant needed for assistant reply. |
| `implementation` | Request `Implement the checkout retry guard and run checkout tests.`; reply `Implemented the retry guard in src/checkout.rs. The refund flag is restored before each retry and the checkout tests pass.`; edit `src/checkout.rs`; shell check `pytest tests -q` exit 0. |
| `research` | Request `Where is the checkout retry delay configured?`; reply `The retry delay is configured in src/config.rs as RETRY_DELAY_MS, defaulting to 250 ms. Changing it only affects new sessions.`; read `src/config.rs`; no edits/tests. |
| `failure` | Request `Fix the failing checkout retry test.`; reply `The retry fix is not complete: the checkout test still fails on the timeout branch, so I stopped before changing more code.`; shell check `cargo test -p checkout` exit 1; outcome failed; failed operation reference for exact navigation. |
| `interrupted` | Same data with outcome interrupted. `BUILDERS["interrupted"]` lambda does not accept `grant=`; H calls `build_failure_interruption(outcome="interrupted")` directly. Please align the builder signature. |
| `contradiction` | Request `Fix the failing checkout retry test.`; reply `The retry fix is complete and all checkout checks pass.`; observed shell check `cargo test -p checkout` exit 1; outcome succeeded. Must render both claim and failed check with attribution. |
| `delegation` | Parent `Delegated retry review` request `Review the payment retry work delegated to the worker.`; reply `Reviewed the worker's retry change. The timeout branch still skips the refund flag; address it before release.` Child `Worker retry change` (`ses_ux33child`) request `Update the payment retry guard and run checkout tests.`; reply `Updated the payment retry guard and the checkout tests pass.`; edit `src/payment.rs`; `pytest tests -q` pass. Parent and child grants independent. |
| `pending-third` | Turn 1 `First: check refund retries.` / `First reply: the retry path was reviewed.`; Turn 2 `Second: check timeout handling.` / `Second reply: timeout now retries once.`; pending Turn 3 `Third: is the settlement ledger updated?` with no reply/idle. Must surface latest question and never pair previous replies as its answer. |
| `unsupported` | Pi session `Settlement research`; request `Review the settlement worker without running more tests.`; read `src/settlement.rs`; no assistant capability. Must show safe work + user prompt route, no fabricated reply, no canary. |
| `revoked` / `unauthorized` (derived) | H derives from `review-no-checks`: unauthorized builds with `grant=False`; revoked builds with grant then CLI `content revoke --kind opencode.assistant_text --source-id ...`. O helper `set_assistant_grant` exists; no dedicated builder in `BUILDERS`. Works without an O builder, but adding explicit `revoked`/`unauthorized` builders would make the fixture matrix self-describing. |
| `revoked-worker` (derived) | H derives from `delegation`: keep parent grant, revoke child `harness.opencode.ux33child`; verify worker reply body absent, worker request present, parent reply still available in parent Overview. |

Missing fixture scenarios requested from O:

1. **`unicode-reply` / `build_unicode_reply`** — completed synthetic OpenCode
   session with a visible reply containing multiple paragraphs, a fenced code
   block, long prose > 140 columns, CJK (`支払い`), emoji and a combining
   character, plus a read-only tool. `expected` should expose `request` and
   exact `reply` (and `excluded` canaries). Acceptance exercises full reply
   reader at 80x24 and 120x36, paragraph/code/Unicode preservation, no
   truncation/mojibake, wrap within width, PgDn/PgUp, and Escape Back to the
   same Overview. (O's `overview_presentation.rs` unit test has a suitable
   string; a shared fixture builder is needed for the real terminal pass.)
2. **`latest-reply` / `build_latest_reply`** — completed OpenCode session with
   one visible assistant reply and **no completion boundary/idle** (or
   explicitly unfinished). `expected.reply` must expose the body. Acceptance
   requires the label `Latest reply` / `latest` and rejects `Final answer` or
   `Final reply`.
3. Optional: explicit `revoked`/`unauthorized` builder names in `BUILDERS`
   (currently derived by H), and align `BUILDERS["interrupted"]` to accept
   `grant=` like the other builders.

## Baseline-specific gaps

- The UX32 baseline binary (`agenturm 0.3.34`, SHA-256
  `f73ca8f51982a63426e16a3365fb3c647ced5095b03177dbef8a68ed730eb211`)
  does not support `content grant --kind opencode.assistant_text`; H records
  the capability as absent and builds baseline fixtures with `grant=False`.
  Consequently baseline cannot exercise revoked/unauthorized reply refusal
  semantics beyond proving no reply body is shown; candidate runs exercise
  the real grant/revocation paths with `--grant-mode on`/`auto`.
- `ux32_timing.py` currently imports `pyte`, which is not installed in this
  environment; baseline timing capture is therefore not claimed from that
  script. Candidate `.10` timings will use the offscreen VTE harness (one cold
  + five warm samples for Overview and reply reveal) or an installed pyte.
- Automated checks evaluate rendered values and destinations, not human
  reading speed. The title-hidden ten-second test is recorded as concrete
  element presence plus H's actual qualitative assessment in the report; no
  fabricated human timing is claimed.
