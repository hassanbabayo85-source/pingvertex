//! Environment-driven resource limits for self-hostable deployments.
//!
//! `ResourceLimits::from_env()` parses the `PV_*` environment variables
//! once and returns an immutable snapshot. The API and worker wire this
//! into an environment-driven resolver at startup; tests that need
//! per-tenant overrides wire the in-memory equivalent instead.

use crate::resource_limits::ResourceLimits;

#[derive(Debug, thiserror::Error)]
pub enum EnvConfigError {
    #[error("environment variable {0} is not a valid integer: {1}")]
    InvalidInteger(&'static str, std::num::ParseIntError),
    #[error("environment variable {0} is out of range for {1}")]
    OutOfRange(&'static str, &'static str),
    #[error("PV_MAX_API_FLOW_STEPS = {configured} exceeds the domain safety ceiling of {max}")]
    ApiFlowStepsExceedsDomainMax { configured: u32, max: u32 },
}

impl ResourceLimits {
    pub fn from_env() -> Result<Self, EnvConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Builds a resource-limit snapshot from an isolated configuration
    /// source. Tests can exercise the production parser without mutating
    /// process-wide environment variables.
    fn from_lookup(
        lookup: impl Fn(&'static str) -> Option<String>,
    ) -> Result<Self, EnvConfigError> {
        let env_u64 = |name: &'static str, default: u64| -> Result<u64, EnvConfigError> {
            match lookup(name) {
                Some(value) => value
                    .trim()
                    .parse()
                    .map_err(|e| EnvConfigError::InvalidInteger(name, e)),
                None => Ok(default),
            }
        };

        let env_u32 = |name: &'static str, default: u32| -> Result<u32, EnvConfigError> {
            let parsed = env_u64(name, u64::from(default))?;
            u32::try_from(parsed).map_err(|_| EnvConfigError::OutOfRange(name, "u32"))
        };

        // Extract and validate max_api_flow_steps before construction so
        // that a misconfiguration fails loudly at startup rather than
        // being silently rejected later by the domain safety ceiling.
        let max_api_flow_steps = env_u32("PV_MAX_API_FLOW_STEPS", 15)?;
        let domain_ceiling = crate::entities::api_flow::MAX_STEPS as u32;
        if max_api_flow_steps > domain_ceiling {
            return Err(EnvConfigError::ApiFlowStepsExceedsDomainMax {
                configured: max_api_flow_steps,
                max: domain_ceiling,
            });
        }

        Ok(Self {
            max_uptime_monitors: env_u32("PV_MAX_UPTIME_MONITORS", 100)?,
            min_uptime_interval_seconds: env_u32("PV_MIN_UPTIME_INTERVAL_SECONDS", 60)?,
            max_regions_per_monitor: env_u32("PV_MAX_REGIONS_PER_MONITOR", 3)?,
            max_heartbeat_monitors: env_u32("PV_MAX_HEARTBEAT_MONITORS", 50)?,
            max_api_flow_monitors: env_u32("PV_MAX_API_FLOW_MONITORS", 30)?,
            max_api_flow_steps,
            max_proxy_entries_per_job: env_u32("PV_MAX_PROXY_ENTRIES_PER_JOB", 5000)?,
            max_concurrent_proxy_jobs: env_u32("PV_MAX_CONCURRENT_PROXY_JOBS", 3)?,
            max_recurring_proxy_monitors: env_u32("PV_MAX_RECURRING_PROXY_MONITORS", 10)?,
            min_recurring_proxy_interval_seconds: std::cmp::max(
                300,
                env_u32("PV_MIN_RECURRING_PROXY_INTERVAL_SECONDS", 300)?,
            ),
            max_recurring_proxy_executions_per_month: env_u64(
                "PV_MAX_RECURRING_PROXY_EXECUTIONS_PER_MONTH",
                86400,
            )?,
            max_rum_sites: env_u32("PV_MAX_RUM_SITES", 10)?,
            max_rum_events_per_month: env_u64("PV_MAX_RUM_EVENTS_PER_MONTH", 500000)?,
            max_status_pages: env_u32("PV_MAX_STATUS_PAGES", 15)?,
            max_api_keys: env_u32("PV_MAX_API_KEYS", 30)?,
            max_team_members: env_u32("PV_MAX_TEAM_MEMBERS", 25)?,
            max_history_retention_days: env_u32("PV_MAX_HISTORY_RETENTION_DAYS", 90)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::api_flow::MAX_STEPS;

    const STEPS: &str = "PV_MAX_API_FLOW_STEPS";

    fn limits_with_steps(value: &str) -> Result<ResourceLimits, EnvConfigError> {
        ResourceLimits::from_lookup(|name| (name == STEPS).then(|| value.to_owned()))
    }

    #[test]
    fn missing_configuration_uses_defaults() {
        let limits = ResourceLimits::from_lookup(|_| None).expect("defaults should be valid");

        assert_eq!(limits.max_api_flow_steps, 15);
        assert_eq!(limits.max_api_flow_monitors, 30);
        assert_eq!(limits.max_uptime_monitors, 100);
        assert_eq!(limits.max_heartbeat_monitors, 50);
        assert_eq!(limits.max_rum_events_per_month, 500_000);
    }

    #[test]
    fn accepts_api_flow_steps_equal_to_domain_ceiling() {
        let limits = limits_with_steps(&MAX_STEPS.to_string()).expect("ceiling should be accepted");

        assert_eq!(limits.max_api_flow_steps as usize, MAX_STEPS);
    }

    #[test]
    fn rejects_api_flow_steps_above_domain_ceiling() {
        let result = limits_with_steps(&(MAX_STEPS + 1).to_string());

        match result {
            Err(EnvConfigError::ApiFlowStepsExceedsDomainMax { configured, max }) => {
                assert_eq!(configured as usize, MAX_STEPS + 1);
                assert_eq!(max as usize, MAX_STEPS);
            }
            other => panic!("expected domain ceiling error, got {other:?}"),
        }
    }

    #[test]
    fn rejects_invalid_integer() {
        assert!(matches!(
            limits_with_steps("invalid"),
            Err(EnvConfigError::InvalidInteger(STEPS, _))
        ));
    }

    #[test]
    fn rejects_negative_integer() {
        assert!(matches!(
            limits_with_steps("-1"),
            Err(EnvConfigError::InvalidInteger(STEPS, _))
        ));
    }

    #[test]
    fn rejects_u32_overflow() {
        let value = u64::from(u32::MAX) + 1;

        assert!(matches!(
            limits_with_steps(&value.to_string()),
            Err(EnvConfigError::OutOfRange(STEPS, "u32"))
        ));
    }

    #[test]
    fn accepts_trimmed_integer() {
        let limits = limits_with_steps("  12  ").expect("trimmed integer should be valid");

        assert_eq!(limits.max_api_flow_steps, 12);
    }

    #[test]
    fn preserves_zero_step_limit() {
        let limits = limits_with_steps("0").expect("zero is a valid configured limit");

        assert_eq!(limits.max_api_flow_steps, 0);
    }

    #[test]
    fn configuration_snapshots_are_independent() {
        let first = limits_with_steps("5").expect("first configuration");
        let second = limits_with_steps("10").expect("second configuration");
        let defaults = ResourceLimits::from_lookup(|_| None).expect("default configuration");

        assert_eq!(first.max_api_flow_steps, 5);
        assert_eq!(second.max_api_flow_steps, 10);
        assert_eq!(defaults.max_api_flow_steps, 15);
    }

    #[test]
    fn preserves_u64_values_above_u32_range() {
        let value = u64::from(u32::MAX) + 1;

        let limits = ResourceLimits::from_lookup(|name| {
            (name == "PV_MAX_RUM_EVENTS_PER_MONTH").then(|| value.to_string())
        })
        .expect("u64 configuration should accept values above u32 range");

        assert_eq!(limits.max_rum_events_per_month, value);
    }

    #[test]
    fn preserves_recurring_proxy_interval_floor() {
        let limits = ResourceLimits::from_lookup(|name| {
            (name == "PV_MIN_RECURRING_PROXY_INTERVAL_SECONDS").then(|| "10".to_owned())
        })
        .expect("proxy interval configuration should be valid");

        assert_eq!(limits.min_recurring_proxy_interval_seconds, 300);
    }
}
