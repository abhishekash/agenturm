# Agenturm Rust 0.3.31

## Saved storage budget preferences

Save a lightweight, balanced, or observatory storage preference from the CLI
or the Storage settings screen. Profile changes use an explicit two-step save;
canceling, navigating, refreshing, and cleanup preview do not persist a staged
selection. Preferences survive restart. A preset resets a prior size override,
an override supplied with the preset wins, and an override-only command keeps
the selected preset.

Storage status compares measured physical allocation with the saved byte budget.
Text, JSON, and Settings show the measured bytes, configured limit, advisory
pressure, and exact overage where applicable. Unknown measurements and
unavailable preferences remain explicit rather than appearing as zero or
unlimited. Explicitly unlimited budgets are shown as unlimited.

## Maintenance safety

Saved preferences are separate from the active maintenance policy. Saving one
does not activate retention, change maintenance cutoffs, delete or compact
data, schedule cleanup, checkpoint SQLite, or throttle collection. The active
policy remains unchanged and is displayed separately. Cleanup preview remains
read-only, and rejected writes preserve the previous saved preference.

## Upgrade

See the [storage preferences guide](../storage-preferences.html) for commands
and Settings usage. This release does not change the history schema; existing
histories do not require migration. Saved budgets are advisory and do not
automatically enforce storage limits.
