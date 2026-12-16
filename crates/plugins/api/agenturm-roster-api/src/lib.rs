//! Trusted read-only projections of explicit native session metadata.
//! These labels are not observations, join keys, prompt previews or permissions.

#![forbid(unsafe_code)]

use std::{collections::BTreeMap, fs::File, path::Path};

#[derive(Default, Debug, PartialEq, Eq)]
pub struct SessionLabel {
    pub title: Option<String>,
    pub workspace: Option<String>,
    pub partial_title: bool,
    /// Native source's last-update clock when the provider exposes one.
    pub updated_at_unix_ns: Option<u64>,
}

pub type Labels = BTreeMap<String, SessionLabel>;

/// Exact session or worker owner within one configured source.
///
/// The legacy [`SessionLabel`] map is keyed by session ID alone and carries the
/// worker only in the request's owner map. Rich readers return this key so the
/// host can preserve exact worker identity and refuse cross-owner delivery.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionOwnerKey {
    pub session_id: String,
    pub worker_id: Option<String>,
}

impl SessionOwnerKey {
    pub fn new(session_id: impl Into<String>, worker_id: Option<impl Into<String>>) -> Self {
        Self {
            session_id: session_id.into(),
            worker_id: worker_id.map(Into::into),
        }
    }
}

/// Additive rich metadata for one exact [`SessionOwnerKey`].
///
/// `title` is verified explicit metadata only. `inferred_title` is a separate,
/// explicitly opted-in fallback (for example a bounded first request) and must
/// never be merged into `title`. The host resolves operator task title, then
/// `title`, then opted-in `inferred_title`, then its stable identity fallback.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct RichSessionLabel {
    pub title: Option<String>,
    pub inferred_title: Option<String>,
    pub workspace: Option<String>,
    pub agent_name: Option<String>,
    pub agent_role: Option<String>,
    pub agent_path: Option<String>,
    pub model_provider: Option<String>,
    pub partial_title: bool,
    /// Native source's last-update clock when the provider exposes one.
    pub updated_at_unix_ns: Option<u64>,
}

pub type RichLabels = BTreeMap<SessionOwnerKey, RichSessionLabel>;

/// Optional capability for a reader to ask whether one same-owner event was
/// admitted by the pinned history. The host supplies source, worker and watermark;
/// the reader cannot choose them or read the event contents.
pub type OwnerEventLookup<'a> = dyn FnMut(&str, &str) -> bool + 'a;
pub type WitnessedRead = fn(LabelRead<'_>, &mut OwnerEventLookup<'_>) -> Labels;

/// A format can opt into a bounded owner lookup without changing the original
/// reader contract. Hosts without this capability can still call `reader.read`.
pub struct Registration {
    pub reader: Reader,
    pub witnessed: Option<WitnessedRead>,
}

/// Only owners on the pinned roster for this one configured source. A worker
/// must match exactly; absence means session-level metadata, not any worker.
pub struct LabelRead<'a> {
    pub path: &'a Path,
    pub file: &'a mut File,
    pub cursor: &'a str,
    pub owners: &'a BTreeMap<String, Option<String>>,
    pub byte_budget: &'a mut u64,
}

/// The host checks config, history, receipt, main file identity and owner before
/// display. A reader proves its native format/committed bytes and checks any
/// companion files again at delivery (e.g. a SQLite WAL). It must never
/// project prompts, commands, tool results or sidecar descriptions as titles.
pub struct Reader {
    pub format: &'static str,
    pub default_plugin: &'static str,
    pub read: fn(LabelRead<'_>) -> Labels,
    pub companions_current: Option<fn(&Path, &str) -> bool>,
}

/// Additive rich-reader capability. Existing [`Registration`] and [`Reader`]
/// plugins stay source-compatible; hosts prefer a rich registration when one
/// matches the configured format or default plugin, otherwise they use the
/// legacy reader.
pub type RichWitnessedRead = fn(LabelRead<'_>, &mut OwnerEventLookup<'_>) -> RichLabels;

pub struct RichReader {
    pub format: &'static str,
    pub default_plugin: &'static str,
    pub read: fn(LabelRead<'_>) -> RichLabels,
    pub companions_current: Option<fn(&Path, &str) -> bool>,
}

pub struct RichRegistration {
    pub reader: RichReader,
    pub witnessed: Option<RichWitnessedRead>,
}
