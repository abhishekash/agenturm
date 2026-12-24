//! Advisory storage-budget pressure classification.

use serde::Serialize;

/// Coarse advisory classification of measured storage against its configured budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoragePressureLevel {
    Unknown,
    Unlimited,
    Normal,
    Warning,
    High,
    AtLimit,
    OverBudget,
}

/// Storage pressure derived from a physical-byte measurement and optional budget.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StoragePressureStatus {
    pub level: StoragePressureLevel,
    pub measured_bytes: Option<u64>,
    pub budget_bytes: Option<u64>,
    pub overage_bytes: Option<u64>,
    /// Stable machine-readable explanation, when the classification is indeterminate.
    pub reason: Option<String>,
}

/// Classifies a measurement without performing maintenance or changing admission.
pub fn storage_pressure_status(
    measured_bytes: Option<u64>,
    budget_bytes: Option<u64>,
) -> StoragePressureStatus {
    let (level, overage_bytes, reason) = match (measured_bytes, budget_bytes) {
        (None, _) => (
            StoragePressureLevel::Unknown,
            None,
            Some("measurement_unavailable".to_owned()),
        ),
        (Some(_), None) => (
            StoragePressureLevel::Unlimited,
            None,
            Some("budget_unlimited".to_owned()),
        ),
        (Some(measured), Some(budget)) if budget == 0 => {
            let level = if measured == 0 {
                StoragePressureLevel::AtLimit
            } else {
                StoragePressureLevel::OverBudget
            };
            (level, Some(measured), None)
        }
        (Some(measured), Some(budget)) => {
            // u64 * 100 fits safely in u128; this avoids rounded percentages.
            let scaled_measurement = u128::from(measured) * 100;
            let scaled_budget = u128::from(budget);
            let level = if scaled_measurement < scaled_budget * 80 {
                StoragePressureLevel::Normal
            } else if scaled_measurement < scaled_budget * 90 {
                StoragePressureLevel::Warning
            } else if scaled_measurement < scaled_budget * 100 {
                StoragePressureLevel::High
            } else if measured == budget {
                StoragePressureLevel::AtLimit
            } else {
                StoragePressureLevel::OverBudget
            };
            (level, Some(measured.saturating_sub(budget)), None)
        }
    };

    StoragePressureStatus {
        level,
        measured_bytes,
        budget_bytes,
        overage_bytes,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::{StoragePressureLevel as Level, storage_pressure_status};

    #[test]
    fn v2_f02_threshold_boundaries_and_recovery() {
        let cases = [
            (79, Level::Normal),
            (80, Level::Warning),
            (89, Level::Warning),
            (90, Level::High),
            (99, Level::High),
            (100, Level::AtLimit),
            (101, Level::OverBudget),
            (79, Level::Normal),
        ];
        for (percent, expected) in cases {
            let status = storage_pressure_status(Some(percent), Some(100));
            assert_eq!(status.level, expected, "{percent}%");
        }
        assert_eq!(
            storage_pressure_status(Some(101), Some(100)).overage_bytes,
            Some(1)
        );
    }

    #[test]
    fn v2_f02_boundaries_use_exact_integer_comparisons() {
        let budget = u64::MAX;
        let at_80 = ((u128::from(budget) * 80).div_ceil(100)) as u64;
        assert_eq!(
            storage_pressure_status(Some(at_80), Some(budget)).level,
            Level::Warning
        );
        assert_eq!(
            storage_pressure_status(Some(budget), Some(budget)).level,
            Level::AtLimit
        );
        let measured = u64::MAX;
        let budget = u64::MAX - 1;
        let status = storage_pressure_status(Some(measured), Some(budget));
        assert_eq!(status.level, Level::OverBudget);
        assert_eq!(status.overage_bytes, Some(1));
    }

    #[test]
    fn v2_f02_missing_unlimited_and_zero_budget_are_explicit() {
        let unknown = storage_pressure_status(None, Some(100));
        assert_eq!(unknown.level, Level::Unknown);
        assert_eq!(unknown.reason.as_deref(), Some("measurement_unavailable"));

        let unlimited = storage_pressure_status(Some(100), None);
        assert_eq!(unlimited.level, Level::Unlimited);
        assert_eq!(unlimited.reason.as_deref(), Some("budget_unlimited"));

        assert_eq!(
            storage_pressure_status(Some(0), Some(0)).level,
            Level::AtLimit
        );
        let over = storage_pressure_status(Some(3), Some(0));
        assert_eq!(over.level, Level::OverBudget);
        assert_eq!(over.overage_bytes, Some(3));
    }
}
