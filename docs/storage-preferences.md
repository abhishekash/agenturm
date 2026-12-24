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

## Offline copy

This guide is also available as [a self-contained HTML page](storage-preferences.html)
for offline reading.
