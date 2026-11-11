//! Periodic reconciliation of `monitors.resource_limit_suspended`.
//!
//! Background
//! ----------
//! Resource-limit enforcement (see
//! `application::use_cases::reconcile_monitor_entitlements`) works by
//! keeping a per-monitor boolean `resource_limit_suspended` in sync
//! with the tenant's configured `max_uptime_monitors` value:
//!
//!   * The oldest `L` monitors remain (or become) eligible.
//!   * The newest `N - L` monitors are suspended.
//!   * The customer's manual `enabled` flag is never overwritten.
//!
//! The database claim filter (`WHERE resource_limit_suspended = false`)
//! added in commit 7df2f3a is the authoritative gate. Reconciliation is
//! what keeps the flag in sync: without it, an operator who lowers
//! `max_uptime_monitors` would leave too many monitors eligible, and a
//! tenant who adds a monitor over the limit would have one extra
//! running until the next sweep.
//!
//! Without this worker, `ReconcileMonitorEntitlementsUseCase` is dead
//! code — the exact bug called out in remediation brief §3 ("no
//! production startup or periodic worker wiring that executes this
//! reconciliation").
//!
//! Sweep shape
//! -----------
//! Every `interval` (default 5 minutes in `worker::main`), this worker:
//!
//!   1. Lists all tenants via `TenantRepository::list_all`.
//!   2. Calls `ReconcileMonitorEntitlementsUseCase::reconcile_batch`
//!      once, passing every tenant ID.
//!   3. Aggregates how many monitors were suspended / unsuspended and
//!      how many tenants failed.
//!   4. Emits three counters and a single info log line if the sweep
//!      changed anything.
//!
//! The use case is idempotent: a second pass over the same tenant with
//! the same limit produces no state change and reports
//! `newly_suspended == 0` / `newly_unsuspended == 0`. So a fast ticker
//! is harmless.

use application::ports::{MonitorRepository, ResourceLimitResolver, TenantRepository};
use application::use_cases::ReconcileMonitorEntitlementsUseCase;
use std::{error::Error, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

pub struct MonitorReconciliationWorker {
    tenant_repository: Arc<dyn TenantRepository>,
    reconcile: ReconcileMonitorEntitlementsUseCase<Arc<dyn MonitorRepository>>,
    interval: Duration,
}

impl MonitorReconciliationWorker {
    pub fn new(
        tenant_repository: Arc<dyn TenantRepository>,
        monitor_repository: Arc<dyn MonitorRepository>,
        resource_limit_resolver: Arc<dyn ResourceLimitResolver>,
        interval: Duration,
    ) -> Self {
        Self {
            tenant_repository,
            reconcile: ReconcileMonitorEntitlementsUseCase::new(
                resource_limit_resolver,
                monitor_repository,
            ),
            interval,
        }
    }

    pub async fn run_once(&self) -> Result<()> {
        let tenants = match self.tenant_repository.list_all().await {
            Ok(ts) => ts,
            Err(err) => {
                warn!(error = %err, "monitor reconciliation: failed to list tenants");
                return Ok(());
            }
        };

        if tenants.is_empty() {
            return Ok(());
        }

        let tenant_ids: Vec<_> = tenants.into_iter().map(|t| t.id).collect();
        let results = self.reconcile.reconcile_batch(&tenant_ids).await;

        let mut suspended_total = 0u64;
        let mut unsuspended_total = 0u64;
        let mut tenant_failures = 0u64;

        for entry in results {
            match entry.outcome {
                Ok(r) => {
                    suspended_total += r.newly_suspended;
                    unsuspended_total += r.newly_unsuspended;
                }
                Err(err) => {
                    tenant_failures += 1;
                    warn!(
                        tenant_id = %entry.tenant_id.0,
                        error = %err,
                        "monitor reconciliation: tenant failed"
                    );
                }
            }
        }

        metrics::counter!("scheduler_monitors_suspended_by_reconciliation_total")
            .increment(suspended_total);
        metrics::counter!("scheduler_monitors_unsuspended_by_reconciliation_total")
            .increment(unsuspended_total);
        metrics::counter!("scheduler_reconciliation_tenant_failures_total")
            .increment(tenant_failures);

        if suspended_total > 0 || unsuspended_total > 0 || tenant_failures > 0 {
            info!(
                suspended = suspended_total,
                unsuspended = unsuspended_total,
                failures = tenant_failures,
                "monitor reconciliation sweep completed"
            );
        }

        Ok(())
    }

    pub async fn run_forever(&self, cancel: CancellationToken) -> Result<()> {
        let mut ticker = tokio::time::interval(self.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    info!("monitor reconciliation worker cancellation requested; shutting down");
                    return Ok(());
                }
                _ = ticker.tick() => {
                    if let Err(err) = self.run_once().await {
                        error!(error = %err, "monitor reconciliation sweep failed");
                    }
                }
            }
        }
    }
}
