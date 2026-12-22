//! Application-level regression tests for API flow creation.

mod common;

use std::sync::Arc;

use application::dto::{ApiFlowStepInput, CreateApiFlowRequest, CreateMonitorRequest};
use application::ports::{ApiFlowRepository, AuditLogEntryRepository};
use application::use_cases::{CreateApiFlowError, CreateApiFlowUseCase, CreateMonitorUseCase};
use common::{auth_user, new_audit_repo};
use domain::entities::{MAX_API_FLOW_MONITORS, MAX_API_FLOW_STEPS};
use domain::shared::ids::{MonitorId, TenantId, UserId};
use domain::shared::types::{AuthenticatedUser, Role, TenantContext};
use domain::{AuditAction, HttpMethod, MonitorKind, ResourceLimits};
use infra::{
    InMemoryApiFlowRepository, InMemoryAuditLogEntryRepository, InMemoryMonitorRepository,
    InMemoryResourceLimitResolver, UuidIdGenerator,
};
use uuid::Uuid;

type FlowUseCase =
    CreateApiFlowUseCase<InMemoryApiFlowRepository, UuidIdGenerator, InMemoryMonitorRepository>;

struct Fixture {
    user: UserId,
    tenant: TenantId,
    monitors: InMemoryMonitorRepository,
    flows: InMemoryApiFlowRepository,
    audit: Arc<dyn AuditLogEntryRepository>,
    resolver: Arc<InMemoryResourceLimitResolver>,
}

impl Fixture {
    fn new(max_flows: u32, max_steps: u32) -> Self {
        let limits = ResourceLimits {
            max_api_flow_monitors: max_flows,
            max_api_flow_steps: max_steps,
            ..ResourceLimits::enterprise_v1_fixture()
        };

        let audit = InMemoryAuditLogEntryRepository::new();

        Self {
            user: UserId(Uuid::new_v4()),
            tenant: TenantId::new(),
            monitors: InMemoryMonitorRepository::new(),
            flows: InMemoryApiFlowRepository::with_audit_repository(audit.clone()),
            audit: Arc::new(audit),
            resolver: Arc::new(InMemoryResourceLimitResolver::new(limits)),
        }
    }

    fn owner(&self) -> AuthenticatedUser {
        auth_user(self.user, self.tenant)
    }

    fn viewer(&self) -> AuthenticatedUser {
        let user = UserId(Uuid::new_v4());

        AuthenticatedUser::new(
            user,
            Role::Viewer,
            TenantContext::with_actor(self.tenant, user),
        )
    }

    fn use_case_without_resolver(&self) -> FlowUseCase {
        CreateApiFlowUseCase::new(
            self.flows.clone(),
            UuidIdGenerator::new(),
            self.monitors.clone(),
        )
    }

    fn use_case(&self) -> FlowUseCase {
        self.use_case_without_resolver()
            .with_resource_limit_resolver(self.resolver.clone())
    }

    async fn create_monitor(&self, name: &str) -> MonitorId {
        let request = CreateMonitorRequest {
            regions: Vec::new(),
            name: name.to_string(),
            url: "https://example.com".to_string(),
            method: HttpMethod::Get,
            expected_status: 200,
            interval_seconds: 300,
            timeout_seconds: 10,
            assertions: vec![],
            is_public: false,
            ssl_check_enabled: true,
            ssl_expiry_warning_days: 14,
            kind: MonitorKind::Flow,
            tcp_port: None,
            dns_record_type: None,
            dns_expected_value: None,
            heartbeat_interval_seconds: None,
            heartbeat_grace_period_seconds: None,
        };

        let monitor = CreateMonitorUseCase::new(
            self.monitors.clone(),
            UuidIdGenerator::new(),
            new_audit_repo(),
        )
        .with_resource_limit_resolver(Arc::new(InMemoryResourceLimitResolver::default_enterprise()))
        .execute(request, self.owner())
        .await
        .expect("flow monitor fixture creation should succeed");

        monitor.id
    }

    async fn flow_count(&self) -> u64 {
        self.flows.count_for_tenant(self.tenant).await.unwrap()
    }

    async fn creation_audit_count(&self) -> usize {
        self.audit
            .list_by_tenant(self.tenant)
            .await
            .unwrap()
            .into_iter()
            .filter(|entry| matches!(entry.action, AuditAction::ApiFlowCreated))
            .count()
    }
}

fn request(monitor_id: MonitorId, step_count: u16) -> CreateApiFlowRequest {
    let steps = (1..=step_count)
        .map(|order| ApiFlowStepInput {
            order,
            name: format!("Step {order}"),
            method: HttpMethod::Get,
            url_template: format!("https://example.com/step/{order}"),
            headers: vec![],
            body: None,
            extract: vec![],
            assertions: vec![],
        })
        .collect();

    CreateApiFlowRequest { monitor_id, steps }
}

#[tokio::test]
async fn owner_can_create_api_flow() {
    let fixture = Fixture::new(3, 5);
    let monitor = fixture.create_monitor("Owner flow").await;

    let flow = fixture
        .use_case()
        .execute(request(monitor, 2), fixture.owner())
        .await
        .unwrap();

    assert_eq!(flow.tenant_id, fixture.tenant);
    assert_eq!(flow.monitor_id, monitor);
    assert_eq!(flow.steps().len(), 2);
    assert_eq!(fixture.flow_count().await, 1);

    let stored = fixture.flows.find_by_id(flow.id).await.unwrap().unwrap();

    assert_eq!(stored.id, flow.id);
    assert_eq!(stored.tenant_id, fixture.tenant);
}

#[tokio::test]
async fn successful_creation_records_exactly_one_audit_entry() {
    let fixture = Fixture::new(3, 5);
    let monitor = fixture.create_monitor("Audit flow").await;

    let flow = fixture
        .use_case()
        .execute(request(monitor, 2), fixture.owner())
        .await
        .unwrap();

    let entries = fixture.audit.list_by_tenant(fixture.tenant).await.unwrap();

    let created: Vec<_> = entries
        .into_iter()
        .filter(|entry| matches!(entry.action, AuditAction::ApiFlowCreated))
        .collect();

    assert_eq!(created.len(), 1);

    let entry = &created[0];

    assert_eq!(entry.actor_user_id, fixture.user);
    assert_eq!(entry.tenant_id, Some(fixture.tenant));
    assert_eq!(entry.target_id, flow.id.0.to_string());
    assert_eq!(entry.metadata["steps"], 2);
    assert_eq!(entry.metadata["monitor_id"], monitor.0.to_string());
}

#[tokio::test]
async fn viewer_cannot_create_api_flow() {
    let fixture = Fixture::new(3, 5);
    let monitor = fixture.create_monitor("Viewer flow").await;

    let result = fixture
        .use_case()
        .execute(request(monitor, 1), fixture.viewer())
        .await;

    assert!(matches!(result, Err(CreateApiFlowError::Forbidden)));
    assert_eq!(fixture.flow_count().await, 0);
    assert_eq!(fixture.creation_audit_count().await, 0);
}

#[tokio::test]
async fn cross_tenant_creation_is_rejected() {
    let fixture = Fixture::new(3, 5);
    let monitor = fixture.create_monitor("Private flow").await;

    let other_tenant = TenantId::new();
    let other_user = UserId(Uuid::new_v4());

    let result = fixture
        .use_case()
        .execute(request(monitor, 1), auth_user(other_user, other_tenant))
        .await;

    assert!(matches!(result, Err(CreateApiFlowError::MonitorNotFound)));

    assert_eq!(fixture.flow_count().await, 0);
    assert_eq!(
        fixture.flows.count_for_tenant(other_tenant).await.unwrap(),
        0
    );

    assert_eq!(fixture.creation_audit_count().await, 0);

    assert!(
        fixture
            .audit
            .list_by_tenant(other_tenant)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn missing_monitor_is_rejected() {
    let fixture = Fixture::new(3, 5);

    let result = fixture
        .use_case()
        .execute(request(MonitorId::new(), 1), fixture.owner())
        .await;

    assert!(matches!(result, Err(CreateApiFlowError::MonitorNotFound)));

    assert_eq!(fixture.flow_count().await, 0);
    assert_eq!(fixture.creation_audit_count().await, 0);
}

#[tokio::test]
async fn duplicate_flow_is_rejected() {
    let fixture = Fixture::new(3, 5);
    let monitor = fixture.create_monitor("Duplicate flow").await;

    let original = fixture
        .use_case()
        .execute(request(monitor, 1), fixture.owner())
        .await
        .unwrap();

    let result = fixture
        .use_case()
        .execute(request(monitor, 2), fixture.owner())
        .await;

    assert!(matches!(result, Err(CreateApiFlowError::FlowAlreadyExists)));

    assert_eq!(fixture.flow_count().await, 1);
    assert_eq!(fixture.creation_audit_count().await, 1);

    let stored = fixture
        .flows
        .find_by_monitor_id(monitor)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(stored.id, original.id);
    assert_eq!(stored.steps().len(), 1);
}

#[tokio::test]
async fn missing_resolver_fails_closed() {
    let fixture = Fixture::new(3, 5);
    let monitor = fixture.create_monitor("Missing resolver").await;

    let result = fixture
        .use_case_without_resolver()
        .execute(request(monitor, 1), fixture.owner())
        .await;

    assert!(matches!(
        result,
        Err(CreateApiFlowError::EntitlementResolverMissing)
    ));

    assert_eq!(fixture.flow_count().await, 0);
    assert_eq!(fixture.creation_audit_count().await, 0);
}

#[tokio::test]
async fn excessive_step_count_is_rejected() {
    let fixture = Fixture::new(3, 2);
    let monitor = fixture.create_monitor("Excessive steps").await;

    let error = fixture
        .use_case()
        .execute(request(monitor, 3), fixture.owner())
        .await
        .unwrap_err();

    match error {
        CreateApiFlowError::ResourceLimitExceeded(limit) => {
            assert_eq!(limit.quota, MAX_API_FLOW_STEPS);
            assert_eq!(limit.allowed, 2);
            assert_eq!(limit.current, 3);
            assert_eq!(limit.action, "reduce_steps_or_increase_limit");
        }
        other => panic!("expected API flow step quota error, got {other:?}"),
    }

    assert_eq!(fixture.flow_count().await, 0);
    assert_eq!(fixture.creation_audit_count().await, 0);
}

#[tokio::test]
async fn exact_step_limit_is_accepted() {
    let fixture = Fixture::new(3, 3);
    let monitor = fixture.create_monitor("Exact step limit").await;

    let flow = fixture
        .use_case()
        .execute(request(monitor, 3), fixture.owner())
        .await
        .unwrap();

    assert_eq!(flow.steps().len(), 3);
    assert_eq!(fixture.flow_count().await, 1);
    assert_eq!(fixture.creation_audit_count().await, 1);
}

#[tokio::test]
async fn zero_flow_quota_prevents_creation() {
    let fixture = Fixture::new(0, 5);
    let monitor = fixture.create_monitor("Zero quota").await;

    let error = fixture
        .use_case()
        .execute(request(monitor, 1), fixture.owner())
        .await
        .unwrap_err();

    match error {
        CreateApiFlowError::ResourceLimitExceeded(limit) => {
            assert_eq!(limit.quota, MAX_API_FLOW_MONITORS);
            assert_eq!(limit.allowed, 0);
            assert_eq!(limit.current, 0);
        }
        other => panic!("expected zero quota error, got {other:?}"),
    }

    assert_eq!(fixture.flow_count().await, 0);
    assert_eq!(fixture.creation_audit_count().await, 0);
}

#[tokio::test]
async fn exhausted_quota_prevents_additional_persistence() {
    let fixture = Fixture::new(1, 5);

    let first = fixture.create_monitor("First flow monitor").await;
    let second = fixture.create_monitor("Second flow monitor").await;

    let original = fixture
        .use_case()
        .execute(request(first, 1), fixture.owner())
        .await
        .unwrap();

    let error = fixture
        .use_case()
        .execute(request(second, 1), fixture.owner())
        .await
        .unwrap_err();

    match error {
        CreateApiFlowError::ResourceLimitExceeded(limit) => {
            assert_eq!(limit.quota, MAX_API_FLOW_MONITORS);
            assert_eq!(limit.current, 1);
            assert_eq!(limit.allowed, 1);
            assert_eq!(limit.action, "increase_resource_limit");
        }
        other => panic!("expected exhausted quota error, got {other:?}"),
    }

    assert_eq!(fixture.flow_count().await, 1);
    assert_eq!(fixture.creation_audit_count().await, 1);

    assert!(
        fixture
            .flows
            .find_by_id(original.id)
            .await
            .unwrap()
            .is_some()
    );

    assert!(
        fixture
            .flows
            .find_by_monitor_id(second)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn rejected_creation_produces_no_creation_audit_entry() {
    let fixture = Fixture::new(2, 1);
    let monitor = fixture.create_monitor("Rejected audit").await;

    let result = fixture
        .use_case()
        .execute(request(monitor, 2), fixture.owner())
        .await;

    assert!(matches!(
        result,
        Err(CreateApiFlowError::ResourceLimitExceeded(_))
    ));

    let entries = fixture.audit.list_by_tenant(fixture.tenant).await.unwrap();

    assert!(entries.is_empty());
    assert_eq!(fixture.flow_count().await, 0);
}

mod insert_conflict_regression {
    use super::*;
    use application::ports::api_flow_repository::{ApiFlowAlreadyExists, ApiFlowQuotaOutcome};
    use application::ports::monitor_repository::RepoResult;
    use async_trait::async_trait;
    use domain::{ApiFlow, ApiFlowId};

    #[derive(Clone, Copy)]
    enum InsertFailure {
        Duplicate,
        Unexpected,
    }

    /// Simulates an insertion failure after a successful preliminary
    /// lookup that found no existing flow.
    struct InsertFailureRepository {
        failure: InsertFailure,
    }

    #[async_trait]
    impl ApiFlowRepository for InsertFailureRepository {
        async fn save(&self, _flow: &ApiFlow) -> RepoResult<()> {
            panic!("creation must use quota-checked persistence")
        }

        async fn update(&self, _flow: &ApiFlow) -> RepoResult<()> {
            panic!("unexpected update during creation")
        }

        async fn update_with_audit(
            &self,
            _flow: &ApiFlow,
            _entry: &domain::AuditLogEntry,
        ) -> RepoResult<bool> {
            Err(std::io::Error::other("unexpected audited update during creation").into())
        }

        async fn delete_with_audit(
            &self,
            _flow: &ApiFlow,
            _entry: &domain::AuditLogEntry,
        ) -> RepoResult<bool> {
            Err(std::io::Error::other("unexpected audited deletion during creation").into())
        }

        async fn delete(&self, _id: ApiFlowId) -> RepoResult<bool> {
            panic!("unexpected deletion during creation")
        }

        async fn delete_for_tenant(
            &self,
            _id: ApiFlowId,
            _tenant_id: TenantId,
        ) -> RepoResult<bool> {
            panic!("unexpected tenant deletion during creation")
        }

        async fn find_by_id(&self, _id: ApiFlowId) -> RepoResult<Option<ApiFlow>> {
            Ok(None)
        }

        async fn find_by_monitor_id(&self, _monitor_id: MonitorId) -> RepoResult<Option<ApiFlow>> {
            Ok(None)
        }

        async fn count_for_tenant(&self, _tenant_id: TenantId) -> RepoResult<u64> {
            Ok(0)
        }

        async fn save_with_audit_if_within_quota(
            &self,
            flow: &ApiFlow,
            limit: u32,
            _entry: &domain::AuditLogEntry,
        ) -> RepoResult<ApiFlowQuotaOutcome> {
            self.save_if_within_quota(flow, limit).await
        }

        async fn save_if_within_quota(
            &self,
            _flow: &ApiFlow,
            _limit: u32,
        ) -> RepoResult<ApiFlowQuotaOutcome> {
            match self.failure {
                InsertFailure::Duplicate => Err(Box::new(ApiFlowAlreadyExists { source: None })),
                InsertFailure::Unexpected => Err(Box::new(std::io::Error::other(
                    "simulated persistence failure",
                ))),
            }
        }
    }

    #[tokio::test]
    async fn insertion_conflict_maps_to_flow_already_exists() {
        let fixture = Fixture::new(10, 5);
        let monitor = fixture.create_monitor("Insertion conflict").await;

        let repository = InsertFailureRepository {
            failure: InsertFailure::Duplicate,
        };

        let use_case =
            CreateApiFlowUseCase::new(repository, UuidIdGenerator::new(), fixture.monitors.clone())
                .with_resource_limit_resolver(fixture.resolver.clone());

        let result = use_case.execute(request(monitor, 1), fixture.owner()).await;

        assert!(matches!(result, Err(CreateApiFlowError::FlowAlreadyExists)));

        assert_eq!(fixture.creation_audit_count().await, 0);
    }

    #[tokio::test]
    async fn unrelated_insertion_failure_preserves_original_error() {
        let fixture = Fixture::new(10, 5);
        let monitor = fixture.create_monitor("Persistence failure").await;

        let repository = InsertFailureRepository {
            failure: InsertFailure::Unexpected,
        };

        let use_case =
            CreateApiFlowUseCase::new(repository, UuidIdGenerator::new(), fixture.monitors.clone())
                .with_resource_limit_resolver(fixture.resolver.clone());

        let error = use_case
            .execute(request(monitor, 1), fixture.owner())
            .await
            .unwrap_err();

        match error {
            CreateApiFlowError::Other(source) => {
                let original = source
                    .downcast_ref::<std::io::Error>()
                    .expect("original persistence error must be preserved");

                assert_eq!(original.to_string(), "simulated persistence failure");
            }
            other => panic!("unexpected error classification: {other:?}"),
        }

        assert_eq!(fixture.creation_audit_count().await, 0);
    }
}

#[tokio::test]
async fn lowered_quota_reports_actual_existing_flow_usage() {
    let fixture = Fixture::new(5, 5);

    for index in 1..=3 {
        let monitor = fixture
            .create_monitor(&format!("Existing flow {index}"))
            .await;

        fixture
            .use_case()
            .execute(request(monitor, 1), fixture.owner())
            .await
            .expect("initial flow creation should succeed");
    }

    assert_eq!(fixture.flow_count().await, 3);
    assert_eq!(fixture.creation_audit_count().await, 3);

    let reduced_limits = ResourceLimits {
        max_api_flow_monitors: 1,
        max_api_flow_steps: 5,
        ..ResourceLimits::enterprise_v1_fixture()
    };

    fixture
        .resolver
        .set_override(fixture.tenant, reduced_limits);

    let additional_monitor = fixture.create_monitor("Flow after limit reduction").await;

    let error = fixture
        .use_case()
        .execute(request(additional_monitor, 1), fixture.owner())
        .await
        .expect_err("creation above the reduced quota must be rejected");

    assert_eq!(fixture.flow_count().await, 3);
    assert_eq!(fixture.creation_audit_count().await, 3);

    assert!(
        fixture
            .flows
            .find_by_monitor_id(additional_monitor)
            .await
            .unwrap()
            .is_none()
    );

    match error {
        CreateApiFlowError::ResourceLimitExceeded(limit) => {
            assert_eq!(limit.quota, MAX_API_FLOW_MONITORS);
            assert_eq!(limit.allowed, 1);
            assert_eq!(limit.action, "increase_resource_limit");

            assert_eq!(
                limit.current, 3,
                "quota rejection must report actual existing usage"
            );
        }
        other => panic!("expected resource limit rejection, got {other:?}"),
    }
}

#[tokio::test]
async fn update_cannot_exceed_tenant_api_flow_step_limit() {
    use application::commands::UpdateApiFlow;
    use application::use_cases::UpdateApiFlowUseCase;

    // Allow three flows but only two steps per flow.
    let fixture = Fixture::new(3, 2);

    let monitor = fixture.create_monitor("Update quota target").await;

    let original = fixture
        .use_case()
        .execute(request(monitor, 2), fixture.owner())
        .await
        .expect("creation at the configured step limit must succeed");

    assert_eq!(original.steps().len(), 2);
    assert_eq!(fixture.flow_count().await, 1);
    assert_eq!(fixture.creation_audit_count().await, 1);

    // Confirm that the configured step quota is active during creation.
    let control_monitor = fixture
        .create_monitor("Update quota creation control")
        .await;

    let creation_error = fixture
        .use_case()
        .execute(request(control_monitor, 3), fixture.owner())
        .await
        .expect_err("creation above the configured limit must fail");

    match creation_error {
        CreateApiFlowError::ResourceLimitExceeded(limit) => {
            assert_eq!(limit.quota, MAX_API_FLOW_STEPS);
            assert_eq!(limit.allowed, 2);
            assert_eq!(limit.current, 3);
        }
        other => panic!("unexpected creation error: {other:?}"),
    }

    let audit_before = fixture.audit.list_by_tenant(fixture.tenant).await.unwrap();

    let update = UpdateApiFlowUseCase::new(fixture.flows.clone(), fixture.monitors.clone())
        .with_resource_limit_resolver(fixture.resolver.clone());

    let command = UpdateApiFlow {
        id: original.id,
        monitor_id: monitor,
        steps: request(monitor, 3).steps,
    };

    let result = update.execute(command, fixture.owner()).await;

    let persisted = fixture
        .flows
        .find_by_id(original.id)
        .await
        .unwrap()
        .expect("original flow must remain persisted");

    let audit_after = fixture.audit.list_by_tenant(fixture.tenant).await.unwrap();

    let update_audits = audit_after
        .iter()
        .filter(|entry| matches!(entry.action, AuditAction::ApiFlowUpdated))
        .count();

    println!("Configured maximum steps: 2");
    println!("Requested update steps: 3");
    println!("Original persisted steps: {}", original.steps().len());
    println!("Persisted steps after update: {}", persisted.steps().len());
    println!("Audit entries before update: {}", audit_before.len());
    println!("Audit entries after update: {}", audit_after.len());
    println!("Update audit entries: {update_audits}");
    println!("Update returned an error: {}", result.is_err());

    let error = result.expect_err("updating an API flow must enforce the tenant step limit");
    let limit = error
        .downcast_ref::<application::errors::ResourceLimitError>()
        .expect("update must return a structured step quota error");

    assert_eq!(limit.quota, MAX_API_FLOW_STEPS);
    assert_eq!(limit.allowed, 2);
    assert_eq!(limit.current, 3);
    assert_eq!(limit.action, "reduce_steps_or_increase_limit");
    assert_eq!(limit.code(), "resource_limit_reached");

    assert_eq!(
        persisted.steps().len(),
        original.steps().len(),
        "a rejected update must preserve the original steps"
    );

    assert_eq!(persisted.id, original.id);
    assert_eq!(persisted.monitor_id, original.monitor_id);
    assert_eq!(persisted.tenant_id, original.tenant_id);
    assert_eq!(persisted.created_at, original.created_at);
    assert_eq!(persisted.updated_at, original.updated_at);

    assert_eq!(
        audit_after, audit_before,
        "a rejected update must leave audit storage unchanged"
    );

    assert_eq!(
        update_audits, 0,
        "a rejected update must not produce an update audit"
    );

    assert_eq!(
        fixture.flow_count().await,
        1,
        "a rejected update must preserve tenant flow usage"
    );
}

#[tokio::test]
async fn update_at_step_limit_succeeds_when_creation_quota_is_full() {
    use application::commands::UpdateApiFlow;
    use application::use_cases::UpdateApiFlowUseCase;

    let fixture = Fixture::new(1, 2);
    let monitor = fixture.create_monitor("Full creation quota").await;
    let original = fixture
        .use_case()
        .execute(request(monitor, 1), fixture.owner())
        .await
        .unwrap();

    assert_eq!(fixture.flow_count().await, 1);

    let updated = UpdateApiFlowUseCase::new(fixture.flows.clone(), fixture.monitors.clone())
        .with_resource_limit_resolver(fixture.resolver.clone())
        .execute(
            UpdateApiFlow {
                id: original.id,
                monitor_id: monitor,
                steps: request(monitor, 2).steps,
            },
            fixture.owner(),
        )
        .await
        .expect("a full creation quota must allow an existing flow update")
        .expect("existing flow must be found");

    assert_eq!(updated.id, original.id);
    assert_eq!(updated.created_at, original.created_at);
    assert_eq!(updated.steps().len(), 2);

    let stored = fixture
        .flows
        .find_by_id(original.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.steps().len(), 2);
    assert_eq!(fixture.flow_count().await, 1);
    assert_eq!(fixture.creation_audit_count().await, 1);

    let entries = fixture.audit.list_by_tenant(fixture.tenant).await.unwrap();
    let updates: Vec<_> = entries
        .iter()
        .filter(|entry| matches!(entry.action, AuditAction::ApiFlowUpdated))
        .collect();

    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].actor_user_id, fixture.user);
    assert_eq!(updates[0].tenant_id, Some(fixture.tenant));
    assert_eq!(updates[0].target_id, original.id.0.to_string());
    assert_eq!(updates[0].metadata["steps"], 2);
}

#[tokio::test]
async fn update_without_resolver_preserves_flow_and_audit() {
    use application::commands::UpdateApiFlow;
    use application::use_cases::UpdateApiFlowUseCase;

    let fixture = Fixture::new(2, 2);
    let monitor = fixture.create_monitor("Missing update resolver").await;
    let original = fixture
        .use_case()
        .execute(request(monitor, 1), fixture.owner())
        .await
        .unwrap();

    let audit_before = fixture.audit.list_by_tenant(fixture.tenant).await.unwrap();

    let error = UpdateApiFlowUseCase::new(fixture.flows.clone(), fixture.monitors.clone())
        .execute(
            UpdateApiFlow {
                id: original.id,
                monitor_id: monitor,
                steps: request(monitor, 2).steps,
            },
            fixture.owner(),
        )
        .await
        .expect_err("missing resolver must reject the update");

    let configuration_error = error
        .downcast_ref::<std::io::Error>()
        .expect("expected a configuration error");

    assert_eq!(
        configuration_error.to_string(),
        "resource limit resolver is not configured"
    );

    let stored = fixture
        .flows
        .find_by_id(original.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.id, original.id);
    assert_eq!(stored.monitor_id, original.monitor_id);
    assert_eq!(stored.tenant_id, original.tenant_id);
    assert_eq!(stored.steps().len(), 1);
    assert_eq!(stored.created_at, original.created_at);
    assert_eq!(stored.updated_at, original.updated_at);
    assert_eq!(fixture.flow_count().await, 1);
    assert_eq!(
        fixture.audit.list_by_tenant(fixture.tenant).await.unwrap(),
        audit_before
    );
}
