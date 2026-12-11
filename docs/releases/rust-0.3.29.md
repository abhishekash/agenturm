# Agenturm Rust 0.3.29

## Open agents while history loads

The cockpit reads the latest session identities from its compact session catalog and makes those rows selectable before loading run states, titles, and attention. The selected session has its own history reader, so opening it does not wait for roster enrichment to finish.

The source-gap lookup previously scanned retained observations for each source. Schema 35 adds an index that stores only source-gap diagnostics. When an older collector still owns the writer lease, the cockpit bounds the compatibility read and labels unverified run states as unavailable. Full session queries continue to use exact evidence.

In two read-only terminal launches against an 8.9 GB history with a 0.3.25 collector, development builds displayed a populated roster in 90–200 ms. Version 0.3.28 did not display a populated roster within 10 seconds on the same history. On the second launch, the selected session overview appeared 171 ms after Enter. These are individual observations, not cold-cache percentiles or measurements of full enrichment or migration.

## Upgrade

See the [installation and upgrade guide](../install.html). Let the upgraded collector take the writer lease to build the new index; the cockpit can display saved sessions while this runs.
