//! Structural provider failures carried by the existing lifecycle reason code.
//! Encodes only the HTTP status, a recognized limit, and the delay reported at failure time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderHttpFailure {
    status: u16,
    monthly_usage_limit: bool,
    pub retry_after_ms: Option<u64>,
}

impl ProviderHttpFailure {
    pub fn new(status: u16, retry_after_ms: Option<u64>) -> Option<Self> {
        (400..=599).contains(&status).then_some(Self {
            status,
            monthly_usage_limit: false,
            retry_after_ms,
        })
    }

    pub fn with_monthly_usage_limit(mut self) -> Self {
        self.monthly_usage_limit = self.status == 429;
        self
    }

    pub fn reason_code(self) -> String {
        let base = if self.monthly_usage_limit {
            "provider_http_429_monthly_limit".to_owned()
        } else {
            format!("provider_http_{}", self.status)
        };
        match self.retry_after_ms {
            Some(ms) => format!("{base}_retry_ms_{ms}"),
            None => base,
        }
    }

    pub fn from_reason(code: &str) -> Option<Self> {
        let code = code.strip_prefix("provider_http_")?;
        let (status, delay) = match code.split_once("_retry_ms_") {
            Some((status, delay)) => (status, Some(delay.parse().ok()?)),
            None => (code, None),
        };
        if status == "429_monthly_limit" {
            return Some(Self::new(429, delay)?.with_monthly_usage_limit());
        }
        Self::new(status.parse().ok()?, delay)
    }
}

impl std::fmt::Display for ProviderHttpFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let description = match self.status {
            401 => "Provider authentication failed",
            403 => "Provider denied access",
            404 => "Provider resource unavailable",
            408 | 504 => "Provider request timed out",
            429 if self.monthly_usage_limit => "Provider monthly usage limit reached",
            429 => "Provider rate limit",
            503 => "Provider temporarily unavailable",
            500..=599 => "Provider server error",
            _ => "Provider rejected the request",
        };
        write!(f, "{description} (HTTP {})", self.status)
    }
}

impl ProviderHttpFailure {
    pub fn reported_delay(self) -> Option<String> {
        let ms = self.retry_after_ms?;
        let secs = ms / 1000;
        let duration = match secs {
            0 => format!("{ms} ms"),
            1..60 => format!("{secs}s"),
            60..3600 => format!("{}m {}s", secs / 60, secs % 60),
            _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
        };
        Some(format!("Retry delay at failure: {duration}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_metadata_round_trips_without_accepting_free_text() {
        for ms in [None, Some(0), Some(395936000), Some(u64::MAX)] {
            let failure = ProviderHttpFailure::new(429, ms).unwrap();
            assert_eq!(
                ProviderHttpFailure::from_reason(&failure.reason_code()),
                Some(failure)
            );
        }
        assert!(ProviderHttpFailure::from_reason("provider_http_200").is_none());
        assert!(ProviderHttpFailure::from_reason("provider_http_429_retry_ms_private").is_none());
    }
}
