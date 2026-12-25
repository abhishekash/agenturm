# Storage budget preferences

Agenturm's storage budget is a saved preference for visibility, not an
activation of retention. Use it to compare measured physical database
allocation with a budget and inspect an advisory warning.

## Inspect and configure

```sh
# Save the balanced preset with a 250 MiB advisory size budget.
agenturm storage configure --profile balanced --max-size-mib 250 --db ./history.sqlite

# Read the preference, current measurement, pressure and active policy.
agenturm storage status --db ./history.sqlite
agenturm storage status --db ./history.sqlite --json

# Preview cleanup. This does not apply a policy or delete anything.
agenturm storage cleanup --dry-run --db ./history.sqlite
```

The command examples use an existing disposable `history.sqlite` when testing.
`--db` selects the history explicitly; omit it only when the default history is
the intended target. `--json` emits the machine-readable status alongside the
same human-readable fields.
The available presets are `lightweight`, `balanced`, and `observatory`.

## Change a saved preference

Choose another preset to replace the saved preset and reset an earlier size
override:

```sh
agenturm storage configure --profile lightweight --db ./history.sqlite
```

An override supplied with a preset wins for that saved preference. An override
without a preset retains the currently selected preset:

```sh
agenturm storage configure --profile balanced --max-size-mib 250 --db ./history.sqlite
agenturm storage configure --max-size-mib 300 --db ./history.sqlite
```

Restart Agenturm and run `storage status` again to verify persistence. The
Settings screen shows the saved preference separately from the active policy.
Select a preset and press **Enter** to stage it; press **Enter** again or
**Ctrl+S** to save. **Esc** cancels the staged choice. Refresh, navigation, and
cleanup preview do not save a preference.

## What the status means

The saved byte budget is compared with measured physical allocation, including
the database and owned SQLite sidecars as reported by status. Pressure is
classified as normal, warning, high, at-limit, or over-budget; over-budget
includes the exact byte overage. These labels are **advisory**.

Saving a preference does not activate retention, change the active maintenance
policy, delete or compact data, schedule a cleanup job, checkpoint SQLite, or
throttle collection. The active policy is shown separately and remains the
policy used by maintenance. `storage cleanup --dry-run` only previews eligible
data and never applies a preference.

When storage measurement or the preference is unavailable, status reports an
unknown state with a reason. Unknown is not zero or unlimited. Unlimited is
reported only when the saved budget itself is explicitly unlimited.

Writes may be refused if the request is stale, the history is read-only or
busy, or the database format is unsupported. A refused write does not replace
the prior preference. Retry after resolving the reported condition, and verify
the result with `storage status`.

## Reclaim free pages when over budget

Stop the cockpit and collectors using this history. For a local Linux or macOS
history, preview physical compaction first:

```sh
agenturm storage compact --if-over-budget --dry-run --db ./history.sqlite
agenturm storage compact --if-over-budget --db ./history.sqlite --json
```

The second command is suitable for a scheduled offline maintenance window.
It checks the saved limit under the writer lock. It skips work without a finite
budget, at or below the limit, or without free SQLite pages. It never expires
observations. Check `saved_budget.skipped` and `saved_budget.remaining_overage_bytes`;
compaction cannot shrink live data or enforce a hard cap. A busy history or
failed verification returns a nonzero exit code.

For example, to check nightly using a user crontab on Linux or macOS, adapt
both absolute paths and choose a time when the history is offline:

```cron
15 3 * * * /absolute/path/to/agenturm storage compact --if-over-budget --db /absolute/path/to/history.sqlite --json
```

Remove the entry to stop the checks. Agenturm does not install a schedule
when you save a preference.

## Expire a batch explicitly

Use this only to delete old observations according to the **saved preset's age
limits**. It works even below the byte budget. For example, Balanced expires
eligible operations older than seven days. Back up the history and its workspace
first. On first use, if this history has never tracked evidence pins, initialize
protection once. If a workspace was lost, restore it instead.

```sh
agenturm storage cleanup --init-protection --db ./history.sqlite
agenturm storage cleanup --dry-run --use-saved --db ./history.sqlite --json
```

Review `eligible`, then replace `TOKEN` with the returned `preview` value:

```sh
agenturm storage cleanup --apply --use-saved --preview TOKEN --db ./history.sqlite
```

Each confirmation covers at most 500 candidates and expires after 15 minutes.
Changes to the history snapshot, saved limits or selected rows require a new
preview. Missing or unverifiable protection blocks cleanup. If `more_possible`
is true, preview the next batch before continuing. Progress survives restart.
Cleanup preserves replay identities and does not change automatic retention.
Logical deletion is not secure erasure. SQLite pages, backups and original
source logs may still contain data. Use the separate compaction command to
reclaim free pages.

## Offline copy

This guide is also available as [a self-contained HTML page](storage-preferences.html)
for offline reading.
