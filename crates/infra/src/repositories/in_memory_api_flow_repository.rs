use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

use super::InMemoryAuditLogEntryRepository;
use application::ports::ApiFlowRepository;
use application::ports::api_flow_repository::ApiFlowAlreadyExists;
use application::ports::api_flow_repository::ApiFlowQuotaOutcome;
use async_trait::async_trait;
use domain::AuditLogEntry;
use domain::{
    entities::ApiFlow,
    shared::ids::{ApiFlowId, MonitorId, TenantId},
};

type RepoResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Clone, Default)]
pub struct InMemoryApiFlowRepository {
    flows: Arc<RwLock<HashMap<ApiFlowId, ApiFlow>>>,
    audit: Option<InMemoryAuditLogEntryRepository>,
}

impl InMemoryApiFlowRepository {
    /// Checks duplicate precedence and tenant quota against the
    /// caller's locked flow collection without modifying storage.
    ///
    /// Returns the current usage when the quota is exhausted.
    /// A permitted creation returns None.
    fn check_creation_quota(
        flows: &HashMap<ApiFlowId, ApiFlow>,
        flow: &ApiFlow,
        limit: u32,
    ) -> RepoResult<Option<u64>> {
        let tenant_id = flow.tenant_id;

        // Match the application-level duplicate check while holding
        // the same write lock used for quota enforcement and insertion.
        let existing = flows
            .values()
            .find(|existing| existing.monitor_id == flow.monitor_id);

        if existing.is_some_and(|existing| existing.tenant_id == tenant_id) {
            return Err(Box::new(ApiFlowAlreadyExists { source: None }));
        }

        let current = flows.values().filter(|f| f.tenant_id == tenant_id).count() as u64;

        if current >= u64::from(limit) {
            return Ok(Some(current));
        }

        // Preserve global monitor uniqueness for all insertion paths.
        if existing.is_some() {
            return Err(Box::new(ApiFlowAlreadyExists { source: None }));
        }

        Ok(None)
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Uses the supplied shared audit storage for audited creation.
    pub fn with_audit_repository(audit: InMemoryAuditLogEntryRepository) -> Self {
        Self {
            audit: Some(audit),
            ..Self::default()
        }
    }
}

#[async_trait]
impl ApiFlowRepository for InMemoryApiFlowRepository {
    async fn save(&self, flow: &ApiFlow) -> RepoResult<()> {
        let mut flows = self.flows.write().unwrap();

        if flows
            .values()
            .any(|existing| existing.monitor_id == flow.monitor_id)
        {
            return Err(Box::new(ApiFlowAlreadyExists { source: None }));
        }

        flows.insert(flow.id, flow.clone());
        Ok(())
    }

    async fn update(&self, flow: &ApiFlow) -> RepoResult<()> {
        self.flows.write().unwrap().insert(flow.id, flow.clone());

        Ok(())
    }

    async fn update_with_audit(&self, flow: &ApiFlow, entry: &AuditLogEntry) -> RepoResult<bool> {
        if entry.tenant_id != Some(flow.tenant_id)
            || entry.target_id != flow.id.0.to_string()
            || !matches!(&entry.action, domain::AuditAction::ApiFlowUpdated)
        {
            return Err("audit entry does not match API flow update".into());
        }

        let audit = self.audit.as_ref().ok_or_else(|| {
            std::io::Error::other("in-memory API flow audit repository is not configured")
        })?;

        let mut flows = self
            .flows
            .write()
            .map_err(|_| std::io::Error::other("in-memory API flow lock poisoned"))?;

        let Some(stored) = flows.get_mut(&flow.id) else {
            return Ok(false);
        };

        if stored.tenant_id != flow.tenant_id || stored.monitor_id != flow.monitor_id {
            return Ok(false);
        }

        let mut prepared = flow.clone();
        prepared.created_at = stored.created_at;

        // Match creation's lock order, flow storage then audit storage.
        // All fallible audit preparation completes before replacing the flow.
        audit.insert_with_resource(entry, || {
            *stored = prepared;
        })?;

        Ok(true)
    }

    async fn delete_with_audit(&self, flow: &ApiFlow, entry: &AuditLogEntry) -> RepoResult<bool> {
        if entry.tenant_id != Some(flow.tenant_id)
            || entry.target_id != flow.id.0.to_string()
            || !matches!(&entry.action, domain::AuditAction::ApiFlowDeleted)
        {
            return Err("audit entry does not match API flow deletion".into());
        }

        let audit = self.audit.as_ref().ok_or_else(|| {
            std::io::Error::other("in-memory API flow audit repository is not configured")
        })?;

        let mut flows = self
            .flows
            .write()
            .map_err(|_| std::io::Error::other("in-memory API flow lock poisoned"))?;

        let Some(stored) = flows.get(&flow.id) else {
            return Ok(false);
        };

        if stored.tenant_id != flow.tenant_id || stored.monitor_id != flow.monitor_id {
            return Ok(false);
        }

        // Match creation and update lock order, flow then audit storage.
        audit.insert_with_resource(entry, || {
            flows.remove(&flow.id);
        })?;

        Ok(true)
    }

    async fn delete(&self, id: ApiFlowId) -> RepoResult<bool> {
        Ok(self.flows.write().unwrap().remove(&id).is_some())
    }

    async fn delete_for_tenant(&self, id: ApiFlowId, tenant_id: TenantId) -> RepoResult<bool> {
        let mut flows = self.flows.write().unwrap();

        let belongs_to_tenant = flows
            .get(&id)
            .map(|flow| flow.tenant_id == tenant_id)
            .unwrap_or(false);

        if belongs_to_tenant {
            Ok(flows.remove(&id).is_some())
        } else {
            Ok(false)
        }
    }

    async fn find_by_id(&self, id: ApiFlowId) -> RepoResult<Option<ApiFlow>> {
        Ok(self.flows.read().unwrap().get(&id).cloned())
    }

    async fn find_by_monitor_id(&self, monitor_id: MonitorId) -> RepoResult<Option<ApiFlow>> {
        Ok(self
            .flows
            .read()
            .unwrap()
            .values()
            .find(|flow| flow.monitor_id == monitor_id)
            .cloned())
    }

    async fn count_for_tenant(&self, tenant_id: TenantId) -> RepoResult<u64> {
        let flows = self.flows.read().unwrap();
        Ok(flows.values().filter(|f| f.tenant_id == tenant_id).count() as u64)
    }

    async fn save_if_within_quota(
        &self,
        flow: &ApiFlow,
        limit: u32,
    ) -> RepoResult<ApiFlowQuotaOutcome> {
        let mut flows = self.flows.write().unwrap();

        if let Some(current) = Self::check_creation_quota(&flows, flow, limit)? {
            return Ok(ApiFlowQuotaOutcome::QuotaExceeded { current });
        }

        flows.insert(flow.id, flow.clone());
        Ok(ApiFlowQuotaOutcome::Saved)
    }

    async fn save_with_audit_if_within_quota(
        &self,
        flow: &ApiFlow,
        limit: u32,
        entry: &AuditLogEntry,
    ) -> RepoResult<ApiFlowQuotaOutcome> {
        if entry.tenant_id != Some(flow.tenant_id)
            || entry.target_id != flow.id.0.to_string()
            || !matches!(&entry.action, domain::AuditAction::ApiFlowCreated)
        {
            return Err("audit entry does not match API flow creation".into());
        }

        let audit = self.audit.as_ref().ok_or_else(|| {
            std::io::Error::other("in-memory API flow audit repository is not configured")
        })?;

        let mut flows = self
            .flows
            .write()
            .map_err(|_| std::io::Error::other("in-memory API flow lock poisoned"))?;

        if let Some(current) = Self::check_creation_quota(&flows, flow, limit)? {
            return Ok(ApiFlowQuotaOutcome::QuotaExceeded { current });
        }

        if flows.contains_key(&flow.id) {
            return Err("duplicate API flow identifier".into());
        }

        flows.try_reserve(1)?;
        let prepared_flow = flow.clone();

        // Lock order is always flow storage followed by audit storage.
        // Neither operation suspends while either lock is held.
        audit.insert_with_resource(entry, || {
            flows.insert(prepared_flow.id, prepared_flow);
        })?;

        Ok(ApiFlowQuotaOutcome::Saved)
    }
}
