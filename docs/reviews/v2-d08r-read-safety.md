# D08R · Candidate read-safety reconciliation

**Disposition: candidate hardening only. D08R remains FAIL / DO_NOT_PROMOTE.** The range reader's exact-cap and decoder probes do not cover every route or prove production enforcement. The parent D14 footprint result still fails: payload-heavy allocated 22,917,120 / 27,291,648 B (83.971184%); the unchanged budget is 8,187,494 B. The read-only codec probe's smallest tested payload bodies alone consumed 8,192,000 B, before maps, indexes or integrity metadata. These changes do not change the stored representation or justify a new size claim.

## D13 contract mapped to D08R

| Candidate route | Enforced or exercised | Still not proven |
| --- | --- | --- |
| Hot and archive range history | Max 256 owners, named per-query locator/VM/page, row, block and decoded-size accounting. The isolated prewarmed range probe proves an exact `pcache2` fetch cap; the sampled negative control overshot by 1. | The regular reader uses sampled progress accounting, not an engine cap. The candidate now checks remaining decoded bytes and record count before decompression; overlap can still retain multiple blocks. Connection/schema setup, grant/snapshot preparation and a whole-operation memory ceiling are not established by the isolated successful probe. |
| External exact replay | The existing 256 authorized-block cap (257th-row probe) is unchanged. The scan now retains one decoded block at a time, verifies the matching map, and keeps checking later blocks for corruption or duplicate exact keys. | No exact per-operation pager ceiling; 256 is a block count, not a byte, memory, or pager bound. Hot exact replay is not covered by the isolated max-size archive test. |
| Telemetry attachment read and replay | Grant and exact event/receipt mapping remain required. Stored-frame and declared-length bounds are checked before copying the blob into Rust. Existing checksummed, canonical decoding still applies. Locator maps similarly reject out-of-bounds frame/decoded lengths before copying the blob into Rust. | No exact pager ceiling or combined route memory proof. The frame checks do not claim a cap on SQLite's internal page cache or on native allocations. |
| Integrity, backup/restore, compaction/recovery | Integrity no longer collects every telemetry payload frame: it checks one row/frame at a time. Full block/index cross-checks, grant checks and verification on backup/restore remain. | Maintenance can scan all candidate data and keeps catalogue-wide sets/maps. It is not a D13 interactive read or covered by the isolated decoder approval. |

## Numeric limits and negative controls

- **D13 measured read budgets** (owner approval 2026-12-22): sparse 536 locator units, 65,536 VM steps, 4,096 pager acquisitions; continuous 136, 65,536 and 2,048 respectively. Acquisitions are SQLite cache hits plus misses, not physical I/O. Sampling is not a hard runtime cap.
- **Owner-approved isolated decoder probe ceilings** (2026-12-23, inclusive): peak requested Rust bytes 1,048,576; retained requested Rust bytes 524,288; declared stack scratch 32,768 B; process peak 65,536 KiB. This scope measures the maximum-block range/external-replay fixture and its controls, not arbitrary multi-block routes or production.
- **Format bounds** are distinct: a D10 block has at most 128 records and 262,144 decoded bytes, with a 525,400-byte overall frame cap; a locator map has a 49,152 B encoded and decoded bound; an attached telemetry payload has a 32,768 B frame and 24,576 B declared decoded bound.
- The new controls compare first-key replay Rust allocation with one vs sixteen blocks, require a missing key to stay missing, and require a corrupt later block to fail despite an earlier hit. A separate oversized stored-payload control checks authorized read and admission replay fail before Rust copies that blob. The controls measure a specific synthetic case, not an approved absolute ceiling.

## Cumulative range decode preflight

The candidate reads the directory's exact block ID with a freshly authenticated grant. It checks the stored block header against remaining byte and record budgets before copying the frame, then checks the authenticated frame's length and count against the stored header before starting Zstandard. An understated SQL length cannot authorize a larger decode. The two-block regression proves inclusive budget admission, incomplete coverage at the same snapshot with resumption, no decoded-byte overshoot for a rejected block, and corrupt header rejection. If a budget stops execution before producing a safe cursor, the reader still fails closed.

This controls declared archive bytes decoded and records visited in this range path. It is not a bound on native allocations, SQLite page-cache memory, overlapping/concurrent reads, or hot-row allocations.

## What remains before completion

1. Preserve the existing seven-profile footprint rule. A new measured lossless layout must leave enough budget for all required metadata; the tested codecs do not. Do not waive/protect less data to obtain a pass.
2. Establish enforceable whole-read pager limits at the actual supported boundaries, not only in the isolated process. Prove whole-operation and concurrent/overlap memory on the paths in the table; obtain scoped independent review. An isolated PASS does not make the outer fields PASS.
3. Run and independently review one composed evidence set only when the safety/footprint changes justify it. No device activation, format selection, retention change, or production wiring is part of this follow-up.
