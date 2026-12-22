use async_trait::async_trait;
use std::sync::Arc;

use domain::AuditLogEntry;
use domain::entities::ApiFlow;
use domain::shared::ids::{ApiFlowId, MonitorId, TenantId};

use crate::ports::monitor_repository::RepoResult;

/// A flow already exists for the requested monitor.
///
/// Infrastructure adapters retain the original error when available.
/// Callers can identify this conflict without depending on SQLx.
#[derive(Debug)]
pub struct ApiFlowAlreadyExists {
    pub source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl std::fmt::Display for ApiFlowAlreadyExists {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an api flow already exists for this monitor")
    }
}

impl std::error::Error for ApiFlowAlreadyExists {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|err| err as &(dyn std::error::Error + 'static))
    }
}

/// Result of an atomic API flow quota check and insertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiFlowQuotaOutcome {
    /// The flow was persisted successfully.
    Saved,

    /// The tenant has reached or exceeded its configured limit.
    /// Usage is captured within the same critical section as enforcement.
    QuotaExceeded { current: u64 },
}

#[async_trait]
pub trait ApiFlowRepository: Send + Sync {
    async fn save(&self, flow: &ApiFlow) -> RepoResult<()>;

    async fn update(&self, flow: &ApiFlow) -> RepoResult<()>;

    /// Updates an existing flow and records its audit atomically.
    /// Matches the flow ID, tenant and monitor without creating a flow.
    /// Returns false when no matching flow exists.
    /// Failure must preserve the original flow, children and audit history.
    async fn update_with_audit(&self, flow: &ApiFlow, entry: &AuditLogEntry) -> RepoResult<bool>;

    /// Deletes the matching flow and its children with an audit atomically.
    /// Matches flow ID, tenant and monitor. Returns false if absent.
    /// An audit failure must preserve all original stored rows.
    async fn delete_with_audit(&self, flow: &ApiFlow, entry: &AuditLogEntry) -> RepoResult<bool>;

    async fn delete(&self, id: ApiFlowId) -> RepoResult<bool>;

    /// SECURITY (P0): tenant-scoped delete — deletes only if the
    /// flow belongs to `tenant_id`. Prefer this over `delete` for
    /// anything reachable from an authenticated HTTP request.
    async fn delete_for_tenant(
        &self,
        id: ApiFlowId,
        tenant_id: domain::shared::ids::TenantId,
    ) -> RepoResult<bool>;

    async fn find_by_id(&self, id: ApiFlowId) -> RepoResult<Option<ApiFlow>>;

    async fn find_by_monitor_id(&self, monitor_id: MonitorId) -> RepoResult<Option<ApiFlow>>;

    /// Tenant-scoped count of API flows. Used by tests and by any code
    /// that needs the current usage figure for observability; the
    /// authoritative quota check is `save_if_within_quota`.
    async fn count_for_tenant(&self, tenant_id: TenantId) -> RepoResult<u64>;

    /// Saves the flow only when its tenant's API flow count is below
    /// `limit` (`max_api_flow_monitors`).
    ///
    /// The tenant is derived from `flow.tenant_id`. Implementations
    /// must perform the quota check and insertion atomically with
    /// respect to concurrent quota-checked creates for that tenant.
    async fn save_if_within_quota(
        &self,
        flow: &ApiFlow,
        limit: u32,
    ) -> RepoResult<ApiFlowQuotaOutcome>;

    /// Atomically checks the tenant quota and persists the flow,
    /// its children and the corresponding creation audit entry.
    ///
    /// A rejected creation must leave no new audit entry.
    /// An audit failure must leave no new flow or children.
    /// Implementations must preserve duplicate conflict precedence.
    async fn save_with_audit_if_within_quota(
        &self,
        flow: &ApiFlow,
        limit: u32,
        entry: &AuditLogEntry,
    ) -> RepoResult<ApiFlowQuotaOutcome>;
}

#[async_trait]
impl<T> ApiFlowRepository for Arc<T>
where
    T: ApiFlowRepository + Send + Sync + ?Sized,
{
    async fn save(&self, flow: &ApiFlow) -> RepoResult<()> {
        (**self).save(flow).await
    }

    async fn update(&self, flow: &ApiFlow) -> RepoResult<()> {
        (**self).update(flow).await
    }

    async fn update_with_audit(&self, flow: &ApiFlow, entry: &AuditLogEntry) -> RepoResult<bool> {
        (**self).update_with_audit(flow, entry).await
    }

    async fn delete_with_audit(&self, flow: &ApiFlow, entry: &AuditLogEntry) -> RepoResult<bool> {
        (**self).delete_with_audit(flow, entry).await
    }

    async fn delete(&self, id: ApiFlowId) -> RepoResult<bool> {
        (**self).delete(id).await
    }

    async fn delete_for_tenant(
        &self,
        id: ApiFlowId,
        tenant_id: domain::shared::ids::TenantId,
    ) -> RepoResult<bool> {
        (**self).delete_for_tenant(id, tenant_id).await
    }

    async fn find_by_id(&self, id: ApiFlowId) -> RepoResult<Option<ApiFlow>> {
        (**self).find_by_id(id).await
    }

    async fn find_by_monitor_id(&self, monitor_id: MonitorId) -> RepoResult<Option<ApiFlow>> {
        (**self).find_by_monitor_id(monitor_id).await
    }

    async fn count_for_tenant(&self, tenant_id: TenantId) -> RepoResult<u64> {
        (**self).count_for_tenant(tenant_id).await
    }

    async fn save_if_within_quota(
        &self,
        flow: &ApiFlow,
        limit: u32,
    ) -> RepoResult<ApiFlowQuotaOutcome> {
        (**self).save_if_within_quota(flow, limit).await
    }

    async fn save_with_audit_if_within_quota(
        &self,
        flow: &ApiFlow,
        limit: u32,
        entry: &AuditLogEntry,
    ) -> RepoResult<ApiFlowQuotaOutcome> {
        (**self)
            .save_with_audit_if_within_quota(flow, limit, entry)
            .await
    }
}
