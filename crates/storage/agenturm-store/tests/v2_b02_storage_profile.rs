//! Contract tests for Agenturm V2 typed storage profiles and compatibility (B02).

#[allow(dead_code)]
#[path = "../src/storage_profile.rs"]
mod storage_profile;

use storage_profile::{
    EffectiveLimit, EffectiveStorageProfile, LimitOrigin, LimitOverride, ProfileSetting,
    STORAGE_PROFILE_METADATA_KEY, STORAGE_PROFILE_VERSION, StorageCategory, StorageProfile,
    StorageProfileError, StorageProfileKind, StoreLifecycle, checked_age_from_days,
    checked_age_from_hours, checked_bytes_from_mib, checked_sqlite_integer,
};

const MIB: u64 = 1024 * 1024;
const SECOND_NS: u64 = 1_000_000_000;
const HOUR_NS: u64 = 60 * 60 * SECOND_NS;
const DAY_NS: u64 = 24 * HOUR_NS;

fn profile_limit(value: Option<u64>) -> EffectiveLimit {
    EffectiveLimit {
        value,
        origin: LimitOrigin::Profile,
    }
}

#[test]
fn v2_b02_profiles() {
    let lightweight = StorageProfile::lightweight();
    assert_eq!(lightweight.version(), STORAGE_PROFILE_VERSION);
    assert_eq!(lightweight.profile(), StorageProfileKind::Lightweight);
    let effective = lightweight.effective();
    assert_eq!(effective.version, STORAGE_PROFILE_VERSION);
    assert_eq!(effective.profile, Some(StorageProfileKind::Lightweight));
    assert_eq!(effective.max_bytes, profile_limit(Some(100 * MIB)));
    assert_eq!(effective.operations, profile_limit(Some(2 * DAY_NS)));
    assert_eq!(effective.telemetry, profile_limit(Some(24 * HOUR_NS)));
    assert_eq!(effective.host_detail, profile_limit(Some(HOUR_NS)));
    assert_eq!(effective.summaries, profile_limit(Some(30 * DAY_NS)));
    assert_eq!(effective.daily_totals, profile_limit(Some(90 * DAY_NS)));
    for setting in ProfileSetting::ALL {
        let limit = effective.limit(setting).value.expect("finite preset limit");
        assert!(checked_sqlite_integer(limit).is_ok());
    }

    let balanced = StorageProfile::balanced().effective();
    assert_eq!(balanced.profile, Some(StorageProfileKind::Balanced));
    assert_eq!(balanced.max_bytes, profile_limit(Some(500 * MIB)));
    assert_eq!(balanced.operations, profile_limit(Some(7 * DAY_NS)));
    assert_eq!(balanced.telemetry, profile_limit(Some(72 * HOUR_NS)));
    assert_eq!(balanced.host_detail, profile_limit(Some(6 * HOUR_NS)));
    assert_eq!(balanced.summaries, profile_limit(Some(180 * DAY_NS)));
    assert_eq!(balanced.daily_totals, profile_limit(Some(365 * DAY_NS)));

    let observatory = StorageProfile::observatory().effective();
    assert_eq!(observatory.profile, Some(StorageProfileKind::Observatory));
    assert_eq!(observatory.max_bytes, profile_limit(None));
    for category in [
        StorageCategory::Operations,
        StorageCategory::Telemetry,
        StorageCategory::HostDetail,
        StorageCategory::Summaries,
        StorageCategory::DailyTotals,
    ] {
        assert_eq!(observatory.limit_for(category), profile_limit(None));
        assert_eq!(observatory.age_limit_ns(category), None);
        assert!(!observatory.age_policy_applies(category));
    }

    assert_eq!(checked_bytes_from_mib(100).unwrap(), 100 * MIB);
    assert_eq!(checked_age_from_days(2).unwrap(), 2 * DAY_NS);
    assert_eq!(checked_age_from_hours(24).unwrap(), 24 * HOUR_NS);
    assert_eq!(checked_sqlite_integer(500 * MIB).unwrap(), 500 * MIB as i64);

    // Negative controls: MiB is binary, and presets are distinct.
    assert_ne!(effective.max_bytes.value, Some(100_000_000));
    assert_ne!(balanced.max_bytes.value, effective.max_bytes.value);
    assert_ne!(balanced.operations.value, effective.operations.value);
    assert_ne!(observatory.max_bytes.value, balanced.max_bytes.value);
}

#[test]
fn v2_b02_invalid() {
    // Zero limits are rejected by checked constructors and validated overrides.
    assert!(matches!(
        checked_bytes_from_mib(0),
        Err(StorageProfileError::ZeroLimit(_))
    ));
    let lightweight = StorageProfile::lightweight();
    for setting in ProfileSetting::ALL {
        assert!(
            lightweight
                .clone()
                .with_override(setting, LimitOverride::Limited(0))
                .is_err(),
            "zero override must be rejected for {setting:?}"
        );
    }

    // Negative, zero, overflowing and unknown persisted fields are rejected.
    let negative =
        r#"{"version":1,"profile":"lightweight","overrides":{"max_bytes":{"limited":-1}}}"#;
    assert!(StorageProfile::from_json(negative).is_err());
    assert!(serde_json::from_str::<StorageProfile>(negative).is_err());
    assert!(
        StorageProfile::resolve_metadata(Some(negative), StoreLifecycle::ExistingHistory).is_err()
    );

    let zero_json =
        r#"{"version":1,"profile":"lightweight","overrides":{"operations":{"limited":0}}}"#;
    assert!(StorageProfile::from_json(zero_json).is_err());
    assert!(serde_json::from_str::<StorageProfile>(zero_json).is_err());

    let sqlite_overflow = r#"{"version":1,"profile":"lightweight","overrides":{"max_bytes":{"limited":9223372036854775808}}}"#;
    assert!(StorageProfile::from_json(sqlite_overflow).is_err());
    assert!(serde_json::from_str::<StorageProfile>(sqlite_overflow).is_err());

    let u64_overflow = r#"{"version":1,"profile":"lightweight","overrides":{"max_bytes":{"limited":18446744073709551616}}}"#;
    assert!(StorageProfile::from_json(u64_overflow).is_err());
    assert!(serde_json::from_str::<StorageProfile>(u64_overflow).is_err());

    let unknown_profile = r#"{"version":1,"profile":"aggressive","overrides":{}}"#;
    assert!(StorageProfile::from_json(unknown_profile).is_err());
    assert!(serde_json::from_str::<StorageProfile>(unknown_profile).is_err());

    let unknown_field = r#"{"version":1,"profile":"observatory","overrides":{},"unexpected":true}"#;
    assert!(StorageProfile::from_json(unknown_field).is_err());

    let unknown_override =
        r#"{"version":1,"profile":"observatory","overrides":{"saved_tasks":{"limited":1}}}"#;
    assert!(StorageProfile::from_json(unknown_override).is_err());

    let unknown_version = r#"{"version":2,"profile":"observatory","overrides":{}}"#;
    assert!(matches!(
        StorageProfile::from_json(unknown_version),
        Err(StorageProfileError::UnsupportedVersion(2))
    ));
    let zero_version = r#"{"version":0,"profile":"observatory","overrides":{}}"#;
    assert!(matches!(
        StorageProfile::from_json(zero_version),
        Err(StorageProfileError::UnsupportedVersion(0))
    ));
    assert!(StorageProfile::from_json(r#"{"profile":"observatory","overrides":{}}"#).is_err());
    assert!(StorageProfile::from_json(r#"{"version":1,"overrides":{}}"#).is_err());

    // Direct construction goes through the same checked range.
    assert!(matches!(
        lightweight
            .clone()
            .with_override(ProfileSetting::MaxBytes, LimitOverride::Limited(u64::MAX)),
        Err(StorageProfileError::LimitExceedsRange(_))
    ));
    assert!(checked_bytes_from_mib(u64::MAX).is_err());
    assert!(checked_age_from_days(u64::MAX).is_err());
    assert!(checked_age_from_hours(u64::MAX).is_err());
    assert!(checked_sqlite_integer(u64::MAX).is_err());
}

#[test]
fn v2_b02_roundtrip() {
    let original = StorageProfile::lightweight()
        .with_override(ProfileSetting::MaxBytes, LimitOverride::Limited(200 * MIB))
        .unwrap()
        .with_override(ProfileSetting::Telemetry, LimitOverride::Unlimited)
        .unwrap()
        .with_age_override(
            StorageCategory::HostDetail,
            LimitOverride::Limited(5 * 60 * SECOND_NS),
        )
        .unwrap();
    assert_eq!(
        original.overrides().max_bytes,
        Some(LimitOverride::Limited(200 * MIB))
    );
    assert_eq!(
        original.overrides().telemetry,
        Some(LimitOverride::Unlimited)
    );

    let encoded = original.to_json().unwrap();
    assert!(encoded.contains("\"max_bytes\""));
    assert!(encoded.contains("\"unlimited\""));

    let reopened = StorageProfile::from_json(&encoded).unwrap();
    assert_eq!(reopened, original);
    let direct: StorageProfile = serde_json::from_str(&encoded).unwrap();
    assert_eq!(direct, original);
    assert_eq!(reopened.version(), STORAGE_PROFILE_VERSION);
    assert_eq!(reopened.profile(), StorageProfileKind::Lightweight);
    assert_eq!(reopened.overrides(), original.overrides());

    let effective = reopened.effective();
    assert_eq!(
        effective.max_bytes,
        EffectiveLimit {
            value: Some(200 * MIB),
            origin: LimitOrigin::Override,
        }
    );
    assert_eq!(
        effective.telemetry,
        EffectiveLimit {
            value: None,
            origin: LimitOrigin::Override,
        }
    );
    assert_eq!(
        effective.operations,
        EffectiveLimit {
            value: Some(2 * DAY_NS),
            origin: LimitOrigin::Profile,
        }
    );
    assert_eq!(
        effective.host_detail,
        EffectiveLimit {
            value: Some(5 * 60 * SECOND_NS),
            origin: LimitOrigin::Override,
        }
    );
    assert_eq!(
        effective.summaries,
        EffectiveLimit {
            value: Some(30 * DAY_NS),
            origin: LimitOrigin::Profile,
        }
    );

    let effective_json = serde_json::to_string(&effective).unwrap();
    let effective_reopened: EffectiveStorageProfile =
        serde_json::from_str(&effective_json).unwrap();
    assert_eq!(effective_reopened, effective);

    let observatory = StorageProfile::observatory()
        .with_override(ProfileSetting::MaxBytes, LimitOverride::Limited(42 * MIB))
        .unwrap()
        .with_override(
            ProfileSetting::DailyTotals,
            LimitOverride::Limited(10 * DAY_NS),
        )
        .unwrap();
    let reopened = StorageProfile::from_json(&observatory.to_json().unwrap()).unwrap();
    assert_eq!(reopened, observatory);
    assert_eq!(
        reopened.effective().max_bytes,
        EffectiveLimit {
            value: Some(42 * MIB),
            origin: LimitOrigin::Override,
        }
    );
    assert_eq!(
        reopened.effective().operations,
        EffectiveLimit {
            value: None,
            origin: LimitOrigin::Profile,
        }
    );

    // Persisted profile metadata is honored over lifecycle defaults.
    let metadata = reopened.to_json().unwrap();
    let resolved =
        StorageProfile::resolve_metadata(Some(&metadata), StoreLifecycle::ExistingHistory).unwrap();
    assert_eq!(resolved, reopened.effective());
}

#[test]
fn v2_b02_legacy() {
    assert_eq!(STORAGE_PROFILE_METADATA_KEY, "storage_profile");
    let legacy = StorageProfile::resolve_metadata(None, StoreLifecycle::ExistingHistory).unwrap();
    assert_eq!(legacy.version, STORAGE_PROFILE_VERSION);
    assert_eq!(legacy.profile, None);
    for setting in ProfileSetting::ALL {
        assert_eq!(
            legacy.limit(setting),
            EffectiveLimit {
                value: None,
                origin: LimitOrigin::Legacy,
            }
        );
    }
    for category in [
        StorageCategory::Operations,
        StorageCategory::Telemetry,
        StorageCategory::HostDetail,
        StorageCategory::Summaries,
        StorageCategory::DailyTotals,
    ] {
        assert_eq!(legacy.age_limit_ns(category), None);
        assert!(!legacy.age_policy_applies(category));
    }
    let serialized = serde_json::to_string(&legacy).unwrap();
    let reopened: EffectiveStorageProfile = serde_json::from_str(&serialized).unwrap();
    assert_eq!(reopened, legacy);

    // A new managed store stays unlimited until Balanced is explicitly qualified.
    let unqualified = StorageProfile::resolve_metadata(
        None,
        StoreLifecycle::NewManagedStore {
            balanced_qualified: false,
        },
    )
    .unwrap();
    assert_eq!(unqualified.profile, None);
    for setting in ProfileSetting::ALL {
        assert_eq!(
            unqualified.limit(setting),
            EffectiveLimit {
                value: None,
                origin: LimitOrigin::Default,
            }
        );
    }

    let qualified = StorageProfile::resolve_metadata(
        None,
        StoreLifecycle::NewManagedStore {
            balanced_qualified: true,
        },
    )
    .unwrap();
    assert_eq!(qualified, StorageProfile::balanced().effective());
    assert_eq!(qualified.profile, Some(StorageProfileKind::Balanced));
    assert_eq!(
        qualified.max_bytes,
        EffectiveLimit {
            value: Some(500 * MIB),
            origin: LimitOrigin::Profile,
        }
    );
    assert_ne!(
        qualified.max_bytes,
        StorageProfile::lightweight().effective().max_bytes
    );
}

#[test]
fn v2_b02_protected() {
    let configured_observatory =
        ProfileSetting::ALL
            .into_iter()
            .fold(StorageProfile::observatory(), |profile, setting| {
                profile
                    .with_override(setting, LimitOverride::Limited(HOUR_NS))
                    .unwrap()
            });
    let profiles = [
        StorageProfile::lightweight(),
        StorageProfile::balanced(),
        StorageProfile::observatory(),
        configured_observatory.clone(),
    ];
    for profile in profiles {
        let effective = profile.effective();
        for category in StorageCategory::PROTECTED {
            assert!(category.is_protected());
            assert_eq!(
                effective.limit_for(category),
                EffectiveLimit {
                    value: None,
                    origin: LimitOrigin::Protected,
                }
            );
            assert_eq!(effective.age_limit_ns(category), None);
            assert!(!effective.age_policy_applies(category));
        }
    }

    // Negative controls: managed categories still receive finite profile values
    // or explicit overrides, proving protected checks are not blanket failures.
    for profile in [StorageProfile::lightweight(), StorageProfile::balanced()] {
        let effective = profile.effective();
        assert!(effective.age_policy_applies(StorageCategory::Operations));
        assert_eq!(
            effective.limit_for(StorageCategory::Operations).origin,
            LimitOrigin::Profile
        );
    }
    let overridden = configured_observatory.effective();
    for category in [
        StorageCategory::Operations,
        StorageCategory::Telemetry,
        StorageCategory::HostDetail,
        StorageCategory::Summaries,
        StorageCategory::DailyTotals,
    ] {
        assert!(overridden.age_policy_applies(category));
        assert_eq!(
            overridden.limit_for(category),
            EffectiveLimit {
                value: Some(HOUR_NS),
                origin: LimitOrigin::Override,
            }
        );
    }

    for category in StorageCategory::PROTECTED {
        for limit in [LimitOverride::Limited(1), LimitOverride::Unlimited] {
            assert!(matches!(
                StorageProfile::balanced().with_age_override(category, limit),
                Err(StorageProfileError::ProtectedCategory(rejected)) if rejected == category
            ));
        }
        assert_eq!(ProfileSetting::for_category(category), None);
    }
    assert!(!StorageCategory::Operations.is_protected());
    assert!(ProfileSetting::for_category(StorageCategory::Operations).is_some());
}
