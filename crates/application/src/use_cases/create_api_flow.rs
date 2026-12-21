use std::{error::Error, fmt, sync::Arc};

use crate::ports::api_flow_repository::{ApiFlowAlreadyExists, ApiFlowQuotaOutcome};
use chrono::Utc;
use serde_json::json;

use crate::{
    dto::{CreateApiFlowRequest, ExtractSourceInput},
    errors::ResourceLimitError,
    ports::{ApiFlowRepository, IdGenerator, MonitorRepository, ResourceLimitResolver},
};
use domain::{
    AuditAction, AuditLogEntry, AuditLogEntryId, ExtractSource, ResourceLimits,
    entities::{ApiFlow, ApiFlowStep, Assertion, MAX_API_FLOW_MONITORS, MAX_API_FLOW_STEPS},
    shared::ids::{TenantId, UserId},
    shared::policies::{AuthorizationPolicy, TenantOwned},
    shared::types::{AuthenticatedUser, Permission},
    value_objects::{FlowHeader, FlowStepName, VariableExtraction},
};

pub type UseCaseResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Debug)]
pub enum CreateApiFlowError {
    Forbidden,
    MonitorNotFound,
    FlowAlreadyExists,
    /// The tenant has hit `max_api_flow_monitors` or the request
    /// exceeds `max_api_flow_steps`. Structured so the API can render
    /// the correct quota id in the response body.
    ResourceLimitExceeded(ResourceLimitError),
    /// The use case was constructed without a `ResourceLimitResolver`.
    /// Matches the pattern of `CreateMonitorError::EntitlementResolverMissing`.
    EntitlementResolverMissing,
    Other(Box<dyn Error + Send + Sync>),
}

impl fmt::Display for CreateApiFlowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Forbidden => write!(
                f,
                "forbidden: you do not have permission to create api flows"
            ),
            Self::MonitorNotFound => write!(f, "monitor not found"),
            Self::FlowAlreadyExists => write!(f, "an api flow already exists for this monitor"),
            Self::ResourceLimitExceeded(pl) => write!(f, "{pl}"),
            Self::EntitlementResolverMissing => {
                write!(f, "resource limit resolver is not configured")
            }
            Self::Other(err) => write!(f, "{err}"),
        }
    }
}

impl Error for CreateApiFlowError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Forbidden => None,
            Self::MonitorNotFound => None,
            Self::FlowAlreadyExists => None,
            Self::ResourceLimitExceeded(_) => None,
            Self::EntitlementResolverMissing => None,
            Self::Other(err) => Some(err.as_ref()),
        }
    }
}

pub struct CreateApiFlowUseCase<R, G, M> {
    repository: R,
    id_generator: G,
    monitor_repository: M,
    resource_limit_resolver: Option<Arc<dyn ResourceLimitResolver>>,
}

impl<R, G, M> CreateApiFlowUseCase<R, G, M>
where
    R: ApiFlowRepository,
    G: IdGenerator,
    M: MonitorRepository,
{
    pub fn new(repository: R, id_generator: G, monitor_repository: M) -> Self {
        Self {
            repository,
            id_generator,
            monitor_repository,
            resource_limit_resolver: None,
        }
    }

    /// Wires in the resolver that provides `max_api_flow_monitors` and
    /// `max_api_flow_steps`. Required for `execute` to succeed — mirrors
    /// the `CreateMonitorUseCase` builder of the same name.
    #[must_use]
    pub fn with_resource_limit_resolver(
        mut self,
        resolver: Arc<dyn ResourceLimitResolver>,
    ) -> Self {
        self.resource_limit_resolver = Some(resolver);
        self
    }

    pub async fn execute(
        &self,
        request: CreateApiFlowRequest,
        authenticated_user: AuthenticatedUser,
    ) -> Result<ApiFlow, CreateApiFlowError> {
        if !authenticated_user.can(Permission::CreateMonitor) {
            return Err(CreateApiFlowError::Forbidden);
        }

        let monitor = self
            .monitor_repository
            .find_by_id(request.monitor_id)
            .await
            .map_err(CreateApiFlowError::Other)?
            .ok_or(CreateApiFlowError::MonitorNotFound)?;

        if !AuthorizationPolicy::same_tenant(
            &authenticated_user.tenant_context(),
            monitor.tenant_id(),
        ) {
            return Err(CreateApiFlowError::MonitorNotFound);
        }

        let existing = self
            .repository
            .find_by_monitor_id(request.monitor_id)
            .await
            .map_err(CreateApiFlowError::Other)?;

        if existing.is_some() {
            return Err(CreateApiFlowError::FlowAlreadyExists);
        }

        let user_id = authenticated_user.user_id();
        let tenant_id = authenticated_user.tenant_context().tenant_id();

        // ── Entitlement snapshot ────────────────────────────────────
        let entitlements = self.resolve_limits(tenant_id).await?;

        // ── Step quota (checked BEFORE building anything) ───────────
        // Fail fast on oversized requests so a rejected flow cannot
        // consume build effort. The domain `MAX_STEPS` ceiling provides
        // defence-in-depth if a caller bypasses the use case.
        if (request.steps.len() as u64) > u64::from(entitlements.max_api_flow_steps) {
            return Err(CreateApiFlowError::ResourceLimitExceeded(
                ResourceLimitError::new(
                    MAX_API_FLOW_STEPS,
                    request.steps.len() as u64,
                    u64::from(entitlements.max_api_flow_steps),
                    "reduce_steps_or_increase_limit",
                ),
            ));
        }

        let flow = self
            .build_flow(request, user_id, tenant_id)
            .await
            .map_err(CreateApiFlowError::Other)?;

        // ── Atomic tenant-scoped monitor quota ──────────────────────
        let audit_entry = Self::build_audit_entry(&flow, user_id);

        match self
            .repository
            .save_with_audit_if_within_quota(
                &flow,
                entitlements.max_api_flow_monitors,
                &audit_entry,
            )
            .await
            .map_err(|err| {
                if err.is::<ApiFlowAlreadyExists>() {
                    CreateApiFlowError::FlowAlreadyExists
                } else {
                    CreateApiFlowError::Other(err)
                }
            })? {
            ApiFlowQuotaOutcome::Saved => {}
            ApiFlowQuotaOutcome::QuotaExceeded { current } => {
                return Err(CreateApiFlowError::ResourceLimitExceeded(
                    ResourceLimitError::new(
                        MAX_API_FLOW_MONITORS,
                        current,
                        u64::from(entitlements.max_api_flow_monitors),
                        "increase_resource_limit",
                    ),
                ));
            }
        }

        Ok(flow)
    }

    async fn resolve_limits(
        &self,
        tenant_id: TenantId,
    ) -> Result<ResourceLimits, CreateApiFlowError> {
        let resolver = self
            .resource_limit_resolver
            .as_ref()
            .ok_or(CreateApiFlowError::EntitlementResolverMissing)?;
        resolver
            .resolve(tenant_id)
            .await
            .map_err(CreateApiFlowError::Other)
    }

    async fn build_flow(
        &self,
        request: CreateApiFlowRequest,
        _user_id: UserId,
        tenant_id: TenantId,
    ) -> UseCaseResult<ApiFlow> {
        let mut steps = Vec::with_capacity(request.steps.len());

        for step_input in request.steps {
            let name =
                FlowStepName::new(step_input.name).map_err(Box::<dyn Error + Send + Sync>::from)?;

            let mut headers = Vec::with_capacity(step_input.headers.len());
            for header_input in step_input.headers {
                // MATAKIN 4 & 6 — Validation: Prevent saving the exact string "***REDACTED***"
                // as a literal secret during initial creation.
                if header_input.secret && header_input.value == "***REDACTED***" {
                    return Err(format!(
                        "cannot use '***REDACTED***' for header '{}' during creation",
                        header_input.name
                    )
                    .into());
                }

                let header =
                    FlowHeader::new(header_input.name, header_input.value, header_input.secret)
                        .map_err(Box::<dyn Error + Send + Sync>::from)?;
                headers.push(header);
            }

            let mut extract = Vec::with_capacity(step_input.extract.len());
            for extraction_input in step_input.extract {
                let source = match extraction_input.source {
                    ExtractSourceInput::StatusCode => ExtractSource::StatusCode,
                    ExtractSourceInput::Header(name) => ExtractSource::Header(name),
                    ExtractSourceInput::JsonPath(path) => ExtractSource::JsonPath(path),
                    ExtractSourceInput::Body => ExtractSource::Body,
                };

                let extraction = VariableExtraction::new(extraction_input.name, source)
                    .map_err(Box::<dyn Error + Send + Sync>::from)?;

                extract.push(extraction);
            }

            let mut assertions = Vec::with_capacity(step_input.assertions.len());
            for input in &step_input.assertions {
                let assertion = Assertion::new(
                    input.response_part.clone(),
                    input.operator.clone(),
                    input.target.clone(),
                    input.expected_value.clone(),
                )
                .map_err(Box::<dyn Error + Send + Sync>::from)?;

                assertions.push(assertion);
            }

            // MATAKIN 6 — Strict Input Limits: Enforced centrally at domain boundary.
            let step = ApiFlowStep::new(
                step_input.order,
                name,
                step_input.method,
                step_input.url_template,
                headers,
                step_input.body,
                extract,
                assertions,
            )
            .map_err(Box::<dyn Error + Send + Sync>::from)?;

            steps.push(step);
        }

        let id = self.id_generator.next_api_flow_id().await;

        let flow = ApiFlow::new(id, request.monitor_id, tenant_id, steps)
            .map_err(Box::<dyn Error + Send + Sync>::from)?;

        Ok(flow)
    }

    fn build_audit_entry(flow: &ApiFlow, user_id: UserId) -> AuditLogEntry {
        AuditLogEntry {
            id: AuditLogEntryId::new(),
            actor_user_id: user_id,
            tenant_id: Some(flow.tenant_id),
            action: AuditAction::ApiFlowCreated,
            target_id: flow.id.0.to_string(),
            metadata: json!({
                "monitor_id": flow.monitor_id.0.to_string(),
                "steps": flow.steps.len(),
            }),
            created_at: Utc::now(),
        }
    }
}
