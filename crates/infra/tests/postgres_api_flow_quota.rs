//! PostgreSQL integration tests for API flow persistence and quotas.
//!
//! These tests require a dedicated, migrated PostgreSQL test database.
//! They use independent tenant fixtures and never truncate shared tables.

mod common;

use std::sync::Arc;

use application::ports::ApiFlowRepository;
use application::ports::api_flow_repository::{ApiFlowAlreadyExists, ApiFlowQuotaOutcome};
use application::ports::monitor_repository::MonitorRepository;
use common::insert_user;
use domain::shared::ids::{ApiFlowId, MonitorId, TenantId, UserId};
use domain::{
    ApiFlow, ApiFlowStep, CheckInterval, ExpectedStatus, FlowHeader, FlowStepName, HttpMethod,
    MonitorBuilder, MonitorKind, MonitorName, Timeout, Url,
};
use infra::{AesGcmProxyCredentialCipher, PostgresApiFlowRepository, PostgresMonitorRepository};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::Barrier;
use uuid::Uuid;

const TEST_SECRET: &str = "synthetic-flow-secret-for-storage-test";

struct Fixture {
    pool: PgPool,
    flows: PostgresApiFlowRepository,
    user: UserId,
    tenant: TenantId,
}

impl Fixture {
    async fn new() -> Self {
        let url = std::env::var("PV_QUOTA_TEST_DATABASE_URL")
            .expect("a dedicated PV_QUOTA_TEST_DATABASE_URL is required");

        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(&url)
            .await
            .expect("dedicated PostgreSQL test database connection failed");

        let identity: (String, String) =
            sqlx::query_as("SELECT current_database()::text, current_user::text")
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(
            identity.0, "pingvertex_quota_test",
            "refusing to write outside the dedicated quota test database"
        );

        assert_eq!(
            identity.1, "pingvertex_test",
            "unexpected PostgreSQL test user"
        );

        let constraint_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1
                FROM pg_constraint
                WHERE conrelid = 'public.api_flows'::regclass
                  AND conname = 'uq_api_flows_monitor_id'
                  AND contype = 'u'
                  AND convalidated
            )",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        assert!(
            constraint_exists,
            "migration 0136 must be applied before testing"
        );

        let user = UserId(Uuid::new_v4());
        let tenant = insert_user(&pool, user).await;

        let cipher = Arc::new(AesGcmProxyCredentialCipher::new([0xAB; 32]));

        let flows = PostgresApiFlowRepository::new(pool.clone(), cipher);

        Self {
            pool,
            flows,
            user,
            tenant,
        }
    }

    async fn monitor(&self) -> MonitorId {
        let id = MonitorId::new();

        let monitor = MonitorBuilder::new(id, self.user, self.tenant)
            .name(MonitorName::new(format!("Flow {}", id.0)).unwrap())
            .url(Url::new("https://example.com".to_string()).unwrap())
            .method(HttpMethod::Get)
            .expected_status(ExpectedStatus::new(200).unwrap())
            .interval(CheckInterval::new(300).unwrap())
            .timeout(Timeout::new(10).unwrap())
            .kind(MonitorKind::Flow)
            .build();

        PostgresMonitorRepository::new(self.pool.clone())
            .save(&monitor)
            .await
            .expect("monitor fixture insertion failed");

        id
    }

    async fn flow(&self) -> ApiFlow {
        make_flow(self.tenant, self.monitor().await)
    }

    async fn count(&self) -> u64 {
        self.flows.count_for_tenant(self.tenant).await.unwrap()
    }

    async fn persisted_count(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM api_flows WHERE tenant_id = $1")
            .bind(self.tenant.0)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

fn make_step(order: u16) -> ApiFlowStep {
    ApiFlowStep::new(
        order,
        FlowStepName::new(format!("Step {order}")).unwrap(),
        HttpMethod::Get,
        format!("https://example.com/step/{order}"),
        vec![
            FlowHeader::new("Authorization", TEST_SECRET, true).unwrap(),
            FlowHeader::new("Accept", "application/json", false).unwrap(),
        ],
        None,
        vec![],
        vec![],
    )
    .unwrap()
}

fn make_flow(tenant: TenantId, monitor: MonitorId) -> ApiFlow {
    ApiFlow::new(
        ApiFlowId::new(),
        monitor,
        tenant,
        vec![make_step(1), make_step(2)],
    )
    .unwrap()
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_persists_flow_and_steps() {
    let fixture = Fixture::new().await;
    let flow = fixture.flow().await;

    let outcome = fixture.flows.save_if_within_quota(&flow, 3).await.unwrap();

    assert_eq!(outcome, ApiFlowQuotaOutcome::Saved);

    let stored = fixture.flows.find_by_id(flow.id).await.unwrap().unwrap();

    assert_eq!(stored.id, flow.id);
    assert_eq!(stored.monitor_id, flow.monitor_id);
    assert_eq!(stored.tenant_id, fixture.tenant);
    assert_eq!(stored.steps().len(), 2);
    assert_eq!(stored.steps()[0].order, 1);
    assert_eq!(stored.steps()[1].order, 2);

    let step_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM api_flow_steps WHERE api_flow_id = $1")
            .bind(flow.id.0)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();

    assert_eq!(step_count, 2);
    assert_eq!(fixture.persisted_count().await, 1);
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_secret_headers_are_encrypted_at_rest() {
    let fixture = Fixture::new().await;
    let flow = fixture.flow().await;

    fixture.flows.save(&flow).await.unwrap();

    let headers: Vec<String> = sqlx::query_scalar(
        "SELECT headers::text
         FROM api_flow_steps
         WHERE api_flow_id = $1",
    )
    .bind(flow.id.0)
    .fetch_all(&fixture.pool)
    .await
    .unwrap();

    assert_eq!(headers.len(), 2);

    for raw in headers {
        assert!(!raw.contains(TEST_SECRET));
        assert!(raw.contains("Authorization"));
        assert!(raw.contains("application/json"));
    }
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_secret_headers_round_trip() {
    let fixture = Fixture::new().await;
    let flow = fixture.flow().await;

    fixture.flows.save(&flow).await.unwrap();

    let stored = fixture
        .flows
        .find_by_monitor_id(flow.monitor_id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(stored.steps().len(), 2);

    for step in stored.steps() {
        let secret = step
            .headers
            .iter()
            .find(|header| header.name() == "Authorization")
            .expect("missing secret header");

        assert!(secret.is_secret());
        assert!(secret.value() == TEST_SECRET);

        let public = step
            .headers
            .iter()
            .find(|header| header.name() == "Accept")
            .expect("missing public header");

        assert!(!public.is_secret());
        assert_eq!(public.value(), "application/json");
    }
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_enforces_exact_quota_boundary() {
    let fixture = Fixture::new().await;

    for _ in 0..3 {
        let flow = fixture.flow().await;

        assert_eq!(
            fixture.flows.save_if_within_quota(&flow, 3).await.unwrap(),
            ApiFlowQuotaOutcome::Saved
        );
    }

    let extra = fixture.flow().await;

    assert_eq!(
        fixture.flows.save_if_within_quota(&extra, 3).await.unwrap(),
        ApiFlowQuotaOutcome::QuotaExceeded { current: 3 }
    );

    assert_eq!(fixture.count().await, 3);
    assert_eq!(fixture.persisted_count().await, 3);

    assert!(fixture.flows.find_by_id(extra.id).await.unwrap().is_none());
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_zero_quota_prevents_creation() {
    let fixture = Fixture::new().await;
    let flow = fixture.flow().await;

    assert_eq!(
        fixture.flows.save_if_within_quota(&flow, 0).await.unwrap(),
        ApiFlowQuotaOutcome::QuotaExceeded { current: 0 }
    );

    assert_eq!(fixture.count().await, 0);
    assert_eq!(fixture.persisted_count().await, 0);
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_tenant_quotas_are_independent() {
    let first = Fixture::new().await;
    let second = Fixture::new().await;

    let a = first.flow().await;
    let b = second.flow().await;
    let extra = first.flow().await;

    assert_eq!(
        first.flows.save_if_within_quota(&a, 1).await.unwrap(),
        ApiFlowQuotaOutcome::Saved
    );

    assert_eq!(
        first.flows.save_if_within_quota(&extra, 1).await.unwrap(),
        ApiFlowQuotaOutcome::QuotaExceeded { current: 1 }
    );

    assert_eq!(
        second.flows.save_if_within_quota(&b, 1).await.unwrap(),
        ApiFlowQuotaOutcome::Saved
    );

    assert_eq!(first.count().await, 1);
    assert_eq!(second.count().await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_concurrent_creations_never_exceed_quota() {
    const LIMIT: u32 = 5;
    const ATTEMPTS: usize = 30;

    let fixture = Fixture::new().await;
    let barrier = Arc::new(Barrier::new(ATTEMPTS));
    let mut tasks = Vec::with_capacity(ATTEMPTS);

    for _ in 0..ATTEMPTS {
        let flow = fixture.flow().await;
        let repo = fixture.flows.clone();
        let barrier = Arc::clone(&barrier);

        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            repo.save_if_within_quota(&flow, LIMIT).await
        }));
    }

    let mut saved = 0;
    let mut rejected = 0;

    for task in tasks {
        match task.await.unwrap().unwrap() {
            ApiFlowQuotaOutcome::Saved => saved += 1,
            ApiFlowQuotaOutcome::QuotaExceeded { current } => {
                assert_eq!(current, u64::from(LIMIT));
                rejected += 1;
            }
        }
    }

    assert_eq!(saved, LIMIT as usize);
    assert_eq!(rejected, ATTEMPTS - LIMIT as usize);
    assert_eq!(fixture.count().await, u64::from(LIMIT));
    assert_eq!(fixture.persisted_count().await, i64::from(LIMIT));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_concurrent_duplicate_creation_persists_one_flow() {
    const ATTEMPTS: usize = 12;

    let fixture = Fixture::new().await;
    let monitor = fixture.monitor().await;
    let barrier = Arc::new(Barrier::new(ATTEMPTS));
    let mut tasks = Vec::with_capacity(ATTEMPTS);

    for _ in 0..ATTEMPTS {
        let flow = make_flow(fixture.tenant, monitor);
        let repo = fixture.flows.clone();
        let barrier = Arc::clone(&barrier);

        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            repo.save_if_within_quota(&flow, 100).await
        }));
    }

    let mut saved = 0;
    let mut duplicates = 0;

    for task in tasks {
        match task.await.unwrap() {
            Ok(ApiFlowQuotaOutcome::Saved) => saved += 1,
            Ok(ApiFlowQuotaOutcome::QuotaExceeded { .. }) => {
                panic!("unexpected quota rejection");
            }
            Err(error) => {
                let conflict = error
                    .downcast_ref::<ApiFlowAlreadyExists>()
                    .expect("expected a typed API flow duplicate conflict");

                let sql_error = conflict
                    .source
                    .as_deref()
                    .and_then(|source| source.downcast_ref::<sqlx::Error>())
                    .expect("duplicate conflict must preserve the SQLx error");

                let database_error = sql_error
                    .as_database_error()
                    .expect("expected database constraint violation");

                assert_eq!(database_error.code().as_deref(), Some("23505"));

                assert_eq!(database_error.constraint(), Some("uq_api_flows_monitor_id"));

                duplicates += 1;
            }
        }
    }

    assert_eq!(saved, 1);
    assert_eq!(duplicates, ATTEMPTS - 1);
    assert_eq!(fixture.persisted_count().await, 1);
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_rejects_mismatched_monitor_tenant() {
    let owner = Fixture::new().await;
    let other = Fixture::new().await;

    let monitor = owner.monitor().await;
    let flow = make_flow(other.tenant, monitor);

    let error = other
        .flows
        .save_if_within_quota(&flow, 5)
        .await
        .unwrap_err();

    let sql_error = error
        .downcast_ref::<sqlx::Error>()
        .expect("expected SQLx foreign-key error");

    let database_error = sql_error.as_database_error().unwrap();

    assert_eq!(database_error.code().as_deref(), Some("23503"));

    assert_eq!(
        database_error.constraint(),
        Some("fk_api_flows_monitor_tenant")
    );

    assert_eq!(owner.count().await, 0);
    assert_eq!(other.count().await, 0);
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_failed_step_insert_rolls_back_entire_flow() {
    let fixture = Fixture::new().await;
    let original = fixture.flow().await;

    fixture.flows.save(&original).await.unwrap();

    let second_monitor = fixture.monitor().await;

    let conflicting_flow = ApiFlow::new(
        ApiFlowId::new(),
        second_monitor,
        fixture.tenant,
        original.steps().to_vec(),
    )
    .unwrap();

    let error = fixture
        .flows
        .save_if_within_quota(&conflicting_flow, 5)
        .await
        .unwrap_err();

    let sql_error = error
        .downcast_ref::<sqlx::Error>()
        .expect("expected SQLx step insertion failure");

    let database_error = sql_error.as_database_error().unwrap();

    assert_eq!(database_error.code().as_deref(), Some("23505"));

    assert_eq!(database_error.constraint(), Some("api_flow_steps_pkey"));

    assert!(
        fixture
            .flows
            .find_by_id(conflicting_flow.id)
            .await
            .unwrap()
            .is_none()
    );

    assert!(
        fixture
            .flows
            .find_by_id(original.id)
            .await
            .unwrap()
            .is_some()
    );

    assert_eq!(fixture.persisted_count().await, 1);
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_deletion_restores_quota_capacity() {
    let fixture = Fixture::new().await;
    let original = fixture.flow().await;

    assert_eq!(
        fixture
            .flows
            .save_if_within_quota(&original, 1)
            .await
            .unwrap(),
        ApiFlowQuotaOutcome::Saved
    );

    assert!(
        fixture
            .flows
            .delete_for_tenant(original.id, fixture.tenant)
            .await
            .unwrap()
    );

    assert_eq!(fixture.count().await, 0);

    let remaining_steps: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM api_flow_steps WHERE api_flow_id = $1")
            .bind(original.id.0)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();

    assert_eq!(remaining_steps, 0);

    let replacement = fixture.flow().await;

    assert_eq!(
        fixture
            .flows
            .save_if_within_quota(&replacement, 1)
            .await
            .unwrap(),
        ApiFlowQuotaOutcome::Saved
    );

    assert_eq!(fixture.persisted_count().await, 1);
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_lowered_quota_preserves_existing_flows() {
    let fixture = Fixture::new().await;

    for _ in 0..3 {
        let flow = fixture.flow().await;

        assert_eq!(
            fixture.flows.save_if_within_quota(&flow, 3).await.unwrap(),
            ApiFlowQuotaOutcome::Saved
        );
    }

    let extra = fixture.flow().await;

    assert_eq!(
        fixture.flows.save_if_within_quota(&extra, 1).await.unwrap(),
        ApiFlowQuotaOutcome::QuotaExceeded { current: 3 }
    );

    assert_eq!(fixture.persisted_count().await, 3);
    assert_eq!(fixture.count().await, 3);
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_duplicate_takes_precedence_over_exhausted_quota() {
    let fixture = Fixture::new().await;

    let original = fixture.flow().await;
    let duplicate = make_flow(fixture.tenant, original.monitor_id);
    let unrelated = fixture.flow().await;

    assert_eq!(
        fixture
            .flows
            .save_if_within_quota(&original, 1)
            .await
            .unwrap(),
        ApiFlowQuotaOutcome::Saved
    );

    for limit in [1, 0] {
        let result = fixture.flows.save_if_within_quota(&duplicate, limit).await;

        match result {
            Err(error) => {
                assert!(
                    error.is::<ApiFlowAlreadyExists>(),
                    "expected a typed duplicate conflict"
                );
            }
            Ok(outcome) => {
                panic!("expected duplicate conflict at limit {limit}, got {outcome:?}");
            }
        }

        assert_eq!(
            fixture
                .flows
                .save_if_within_quota(&unrelated, limit)
                .await
                .unwrap(),
            ApiFlowQuotaOutcome::QuotaExceeded { current: 1 }
        );

        assert_eq!(fixture.count().await, 1);
        assert_eq!(fixture.persisted_count().await, 1);

        assert!(
            fixture
                .flows
                .find_by_id(duplicate.id)
                .await
                .unwrap()
                .is_none()
        );

        assert!(
            fixture
                .flows
                .find_by_id(unrelated.id)
                .await
                .unwrap()
                .is_none()
        );

        let stored = fixture
            .flows
            .find_by_monitor_id(original.monitor_id)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(stored.id, original.id);
        assert_eq!(stored.tenant_id, fixture.tenant);
    }
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_audit_failure_rolls_back_flow_creation() {
    use application::dto::{ApiFlowStepInput, CreateApiFlowRequest};
    use application::use_cases::{CreateApiFlowError, CreateApiFlowUseCase};
    use domain::shared::types::{AuthenticatedUser, Role, TenantContext};
    use infra::{InMemoryResourceLimitResolver, UuidIdGenerator};

    let fixture = Fixture::new().await;
    let monitor = fixture.monitor().await;

    // A valid tenant and monitor are retained. The synthetic actor
    // intentionally has no users row, forcing the audit FK to reject
    // the creation event.
    let missing_actor = UserId(Uuid::new_v4());

    let actor_exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
            .bind(missing_actor.0)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();

    assert!(
        !actor_exists,
        "audit failure fixture must have no actor row"
    );

    let authenticated = AuthenticatedUser::new(
        missing_actor,
        Role::Owner,
        TenantContext::with_actor(fixture.tenant, missing_actor),
    );

    let use_case = CreateApiFlowUseCase::new(
        fixture.flows.clone(),
        UuidIdGenerator::new(),
        PostgresMonitorRepository::new(fixture.pool.clone()),
    )
    .with_resource_limit_resolver(Arc::new(InMemoryResourceLimitResolver::default_enterprise()));

    let request = CreateApiFlowRequest {
        monitor_id: monitor,
        steps: (1..=2)
            .map(|order| ApiFlowStepInput {
                order,
                name: format!("Audit rollback step {order}"),
                method: HttpMethod::Get,
                url_template: format!("https://example.com/audit-rollback/{order}"),
                headers: vec![],
                body: None,
                extract: vec![],
                assertions: vec![],
            })
            .collect(),
    };

    assert_eq!(fixture.persisted_count().await, 0);

    let error = use_case
        .execute(request, authenticated)
        .await
        .expect_err("audit insertion failure must reject creation");

    match error {
        CreateApiFlowError::Other(source) => {
            let sql_error = source
                .downcast_ref::<sqlx::Error>()
                .expect("expected PostgreSQL audit insertion error");

            let database_error = sql_error
                .as_database_error()
                .expect("expected a database constraint violation");

            assert_eq!(database_error.code().as_deref(), Some("23503"));

            assert_eq!(
                database_error.constraint(),
                Some("audit_log_actor_user_id_fkey"),
                "failure must originate from audit actor validation"
            );
        }
        other => panic!("unexpected creation error: {other:?}"),
    }

    let flow_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM api_flows
         WHERE monitor_id = $1 AND tenant_id = $2",
    )
    .bind(monitor.0)
    .bind(fixture.tenant.0)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();

    let step_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM api_flow_steps s
         JOIN api_flows f ON f.id = s.api_flow_id
         WHERE f.monitor_id = $1 AND f.tenant_id = $2",
    )
    .bind(monitor.0)
    .bind(fixture.tenant.0)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();

    let audit_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM audit_log
         WHERE tenant_id = $1 AND actor_user_id = $2",
    )
    .bind(fixture.tenant.0)
    .bind(missing_actor.0)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();

    println!("Persisted flows after audit failure: {flow_count}");
    println!("Persisted steps after audit failure: {step_count}");
    println!("Persisted audit entries after failure: {audit_count}");

    assert_eq!(
        (flow_count, step_count, audit_count),
        (0, 0, 0),
        "audit failure must roll back the complete flow creation"
    );

    assert_eq!(fixture.count().await, 0);
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_successful_creation_persists_exactly_one_audit_entry() {
    use application::dto::{ApiFlowStepInput, CreateApiFlowRequest};
    use application::use_cases::CreateApiFlowUseCase;
    use domain::shared::types::{AuthenticatedUser, Role, TenantContext};
    use infra::{InMemoryResourceLimitResolver, UuidIdGenerator};

    let fixture = Fixture::new().await;
    let monitor = fixture.monitor().await;

    let authenticated = AuthenticatedUser::new(
        fixture.user,
        Role::Owner,
        TenantContext::with_actor(fixture.tenant, fixture.user),
    );

    let use_case = CreateApiFlowUseCase::new(
        fixture.flows.clone(),
        UuidIdGenerator::new(),
        PostgresMonitorRepository::new(fixture.pool.clone()),
    )
    .with_resource_limit_resolver(Arc::new(InMemoryResourceLimitResolver::default_enterprise()));

    let request = CreateApiFlowRequest {
        monitor_id: monitor,
        steps: (1..=2)
            .map(|order| ApiFlowStepInput {
                order,
                name: format!("Successful audit step {order}"),
                method: HttpMethod::Get,
                url_template: format!("https://example.com/audit-success/{order}"),
                headers: vec![],
                body: None,
                extract: vec![],
                assertions: vec![],
            })
            .collect(),
    };

    assert_eq!(fixture.persisted_count().await, 0);
    assert_eq!(fixture.count().await, 0);

    let initial_audit_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM audit_log
         WHERE tenant_id = $1 AND action = 'ApiFlowCreated'",
    )
    .bind(fixture.tenant.0)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();

    assert_eq!(
        initial_audit_count, 0,
        "fresh tenant must have no API flow creation audits"
    );

    let flow = use_case
        .execute(request, authenticated)
        .await
        .expect("valid audited API flow creation must succeed");

    assert_eq!(flow.monitor_id, monitor);
    assert_eq!(flow.tenant_id, fixture.tenant);
    assert_eq!(flow.steps().len(), 2);

    let stored = fixture
        .flows
        .find_by_id(flow.id)
        .await
        .expect("flow retrieval must succeed")
        .expect("created flow must be persisted");

    assert_eq!(stored.id, flow.id);
    assert_eq!(stored.monitor_id, monitor);
    assert_eq!(stored.tenant_id, fixture.tenant);
    assert_eq!(stored.steps().len(), 2);

    let flow_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM api_flows
         WHERE id = $1
           AND monitor_id = $2
           AND tenant_id = $3",
    )
    .bind(flow.id.0)
    .bind(monitor.0)
    .bind(fixture.tenant.0)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();

    let step_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM api_flow_steps
         WHERE api_flow_id = $1",
    )
    .bind(flow.id.0)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();

    let audit_entries: Vec<(Uuid, Option<Uuid>, String, String, serde_json::Value)> =
        sqlx::query_as(
            "SELECT actor_user_id,
                tenant_id,
                action,
                target_id,
                metadata
         FROM audit_log
         WHERE tenant_id = $1
           AND action = 'ApiFlowCreated'",
        )
        .bind(fixture.tenant.0)
        .fetch_all(&fixture.pool)
        .await
        .unwrap();

    println!("Persisted API flows: {flow_count}");
    println!("Persisted API flow steps: {step_count}");
    println!("Persisted creation audit entries: {}", audit_entries.len());

    assert_eq!(flow_count, 1, "exactly one flow must persist");
    assert_eq!(step_count, 2, "both flow steps must persist");

    assert_eq!(
        audit_entries.len(),
        1,
        "successful creation must persist exactly one creation audit"
    );

    let (actor_id, tenant_id, action, target_id, metadata) = &audit_entries[0];

    assert_eq!(
        *actor_id, fixture.user.0,
        "audit actor must match the authenticated owner"
    );

    assert_eq!(
        *tenant_id,
        Some(fixture.tenant.0),
        "audit tenant must match the flow tenant"
    );

    assert_eq!(action, "ApiFlowCreated", "incorrect audit action");

    assert_eq!(
        target_id,
        &flow.id.0.to_string(),
        "audit target must identify the created flow"
    );

    assert_eq!(
        metadata["monitor_id"],
        monitor.0.to_string(),
        "audit metadata must identify the correct monitor"
    );

    assert_eq!(
        metadata["steps"], 2,
        "audit metadata must record the correct step count"
    );

    let target_audit_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM audit_log
         WHERE target_id = $1
           AND action = 'ApiFlowCreated'",
    )
    .bind(flow.id.0.to_string())
    .fetch_one(&fixture.pool)
    .await
    .unwrap();

    assert_eq!(
        target_audit_count, 1,
        "the created flow must have exactly one creation audit globally"
    );

    assert_eq!(fixture.persisted_count().await, 1);

    let quota_usage = fixture.count().await;

    println!("Consumed API flow quota: {quota_usage}");

    assert_eq!(
        quota_usage, 1,
        "successful creation must consume exactly one quota slot"
    );
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_audit_failure_preserves_original_flow_update() {
    use application::commands::UpdateApiFlow;
    use application::dto::ApiFlowStepInput;
    use application::use_cases::UpdateApiFlowUseCase;
    use domain::shared::types::{AuthenticatedUser, Role, TenantContext};
    use infra::InMemoryResourceLimitResolver;

    async fn snapshot(pool: &PgPool, flow_id: Uuid) -> serde_json::Value {
        sqlx::query_scalar(
            "SELECT jsonb_build_object(
                'flow', to_jsonb(f),
                'steps', (
                    SELECT COALESCE(
                        jsonb_agg(to_jsonb(s) ORDER BY s.id), '[]'::jsonb
                    )
                    FROM api_flow_steps s
                    WHERE s.api_flow_id = f.id
                ),
                'assertions', (
                    SELECT COALESCE(
                        jsonb_agg(to_jsonb(a) ORDER BY a.id), '[]'::jsonb
                    )
                    FROM monitor_assertions a
                    JOIN api_flow_steps s ON s.id = a.api_flow_step_id
                    WHERE s.api_flow_id = f.id
                )
            )
            FROM api_flows f WHERE f.id = $1",
        )
        .bind(flow_id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    let fixture = Fixture::new().await;
    let original = fixture.flow().await;
    fixture.flows.save(&original).await.unwrap();

    let before = snapshot(&fixture.pool, original.id.0).await;

    let audit_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE tenant_id = $1")
            .bind(fixture.tenant.0)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();

    let missing_actor = UserId(Uuid::new_v4());
    let actor_exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
            .bind(missing_actor.0)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert!(!actor_exists);

    let authenticated = AuthenticatedUser::new(
        missing_actor,
        Role::Owner,
        TenantContext::with_actor(fixture.tenant, missing_actor),
    );

    let update = UpdateApiFlowUseCase::new(
        fixture.flows.clone(),
        PostgresMonitorRepository::new(fixture.pool.clone()),
    )
    .with_resource_limit_resolver(Arc::new(InMemoryResourceLimitResolver::default_enterprise()));

    let error = update
        .execute(
            UpdateApiFlow {
                id: original.id,
                monitor_id: original.monitor_id,
                steps: vec![ApiFlowStepInput {
                    order: 1,
                    name: "Replacement that must roll back".into(),
                    method: HttpMethod::Get,
                    url_template: "https://example.com/rejected-update".into(),
                    headers: vec![],
                    body: None,
                    extract: vec![],
                    assertions: vec![],
                }],
            },
            authenticated,
        )
        .await
        .expect_err("audit failure must reject update");

    let database_error = error
        .downcast_ref::<sqlx::Error>()
        .expect("original SQLx error must remain accessible")
        .as_database_error()
        .expect("expected an audit constraint violation");

    assert_eq!(database_error.code().as_deref(), Some("23503"));
    assert_eq!(
        database_error.constraint(),
        Some("audit_log_actor_user_id_fkey")
    );

    let after = snapshot(&fixture.pool, original.id.0).await;

    let audit_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE tenant_id = $1")
            .bind(fixture.tenant.0)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();

    println!(
        "Original stored step count: {}",
        before["steps"].as_array().unwrap().len()
    );
    println!(
        "Stored step count after audit failure: {}",
        after["steps"].as_array().unwrap().len()
    );
    println!("Audit count before: {audit_before}");
    println!("Audit count after: {audit_after}");
    println!("Original stored flow preserved: {}", before == after);

    assert_eq!(
        before, after,
        "audit failure must preserve the original flow and child rows"
    );
    assert_eq!(audit_before, audit_after);
    assert_eq!(fixture.count().await, 1);
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_successful_update_persists_one_audit_and_preserves_secret() {
    use application::commands::UpdateApiFlow;
    use application::dto::{ApiFlowStepInput, FlowHeaderInput};
    use application::use_cases::UpdateApiFlowUseCase;
    use domain::shared::types::{AuthenticatedUser, Role, TenantContext};
    use infra::InMemoryResourceLimitResolver;

    let fixture = Fixture::new().await;
    let original = fixture.flow().await;
    fixture.flows.save(&original).await.unwrap();

    let before = fixture
        .flows
        .find_by_id(original.id)
        .await
        .unwrap()
        .unwrap();

    let authenticated = AuthenticatedUser::new(
        fixture.user,
        Role::Owner,
        TenantContext::with_actor(fixture.tenant, fixture.user),
    );

    let updated = UpdateApiFlowUseCase::new(
        fixture.flows.clone(),
        PostgresMonitorRepository::new(fixture.pool.clone()),
    )
    .with_resource_limit_resolver(Arc::new(InMemoryResourceLimitResolver::default_enterprise()))
    .execute(
        UpdateApiFlow {
            id: original.id,
            monitor_id: original.monitor_id,
            steps: vec![ApiFlowStepInput {
                order: 1,
                name: "Updated health check".into(),
                method: HttpMethod::Get,
                url_template: "https://example.com/updated-health".into(),
                headers: vec![FlowHeaderInput {
                    name: "Authorization".into(),
                    value: "***REDACTED***".into(),
                    secret: true,
                }],
                body: None,
                extract: vec![],
                assertions: vec![],
            }],
        },
        authenticated,
    )
    .await
    .expect("valid audited update must succeed")
    .expect("existing flow must be found");

    assert_eq!(updated.id, original.id);
    assert_eq!(updated.steps().len(), 1);

    let stored = fixture
        .flows
        .find_by_id(original.id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(stored.monitor_id, original.monitor_id);
    assert_eq!(stored.tenant_id, fixture.tenant);
    assert_eq!(stored.created_at, before.created_at);
    assert_eq!(stored.steps().len(), 1);
    assert_eq!(
        stored.steps()[0].url_template,
        "https://example.com/updated-health"
    );
    assert_eq!(stored.steps()[0].headers[0].value(), TEST_SECRET);
    assert_eq!(fixture.count().await, 1);

    let audits: Vec<(Uuid, Option<Uuid>, String, String, serde_json::Value)> = sqlx::query_as(
        "SELECT actor_user_id, tenant_id, action, target_id, metadata
             FROM audit_log
             WHERE tenant_id = $1",
    )
    .bind(fixture.tenant.0)
    .fetch_all(&fixture.pool)
    .await
    .unwrap();

    assert_eq!(audits.len(), 1);
    let (actor, tenant, action, target, metadata) = &audits[0];
    assert_eq!(*actor, fixture.user.0);
    assert_eq!(*tenant, Some(fixture.tenant.0));
    assert_eq!(action, "ApiFlowUpdated");
    assert_eq!(target, &original.id.0.to_string());
    assert_eq!(metadata["monitor_id"], original.monitor_id.0.to_string());
    assert_eq!(metadata["steps"], 1);

    let raw_headers: serde_json::Value =
        sqlx::query_scalar("SELECT headers FROM api_flow_steps WHERE api_flow_id = $1")
            .bind(original.id.0)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();

    assert!(
        !raw_headers.to_string().contains(TEST_SECRET),
        "secret must remain encrypted in PostgreSQL"
    );
    assert!(
        !raw_headers.to_string().contains("***REDACTED***"),
        "redaction marker must not replace the original secret"
    );

    println!("Updated flow step count: {}", stored.steps().len());
    println!("Persisted update audits: {}", audits.len());
    println!("Original secret preserved and encrypted at rest.");
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_audited_update_rejects_missing_or_mismatched_flow() {
    use chrono::Utc;
    use domain::{AuditAction, AuditLogEntry, AuditLogEntryId};
    use serde_json::json;

    async fn snapshot(pool: &PgPool, flow_id: Uuid) -> serde_json::Value {
        sqlx::query_scalar(
            "SELECT jsonb_build_object(
                'flow', to_jsonb(f),
                'steps', (
                    SELECT COALESCE(
                        jsonb_agg(to_jsonb(s) ORDER BY s.id), '[]'::jsonb
                    )
                    FROM api_flow_steps s WHERE s.api_flow_id = f.id
                ),
                'assertions', (
                    SELECT COALESCE(
                        jsonb_agg(to_jsonb(a) ORDER BY a.id), '[]'::jsonb
                    )
                    FROM monitor_assertions a
                    JOIN api_flow_steps s ON s.id = a.api_flow_step_id
                    WHERE s.api_flow_id = f.id
                )
            ) FROM api_flows f WHERE f.id = $1",
        )
        .bind(flow_id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    let fixture = Fixture::new().await;
    let original = fixture.flow().await;
    fixture.flows.save(&original).await.unwrap();
    let before = snapshot(&fixture.pool, original.id.0).await;

    let mut missing = original.clone();
    missing.id = ApiFlowId::new();
    let missing_id = missing.id;

    let mut wrong_tenant = original.clone();
    wrong_tenant.tenant_id = TenantId::new();

    let mut wrong_monitor = original.clone();
    wrong_monitor.monitor_id = MonitorId::new();

    for (label, mut candidate) in [
        ("missing flow", missing),
        ("wrong tenant", wrong_tenant),
        ("wrong monitor", wrong_monitor),
    ] {
        candidate.steps[0].url_template = "https://example.com/must-not-persist".into();
        candidate.updated_at = shared::time::utc_now();

        let entry = AuditLogEntry {
            id: AuditLogEntryId::new(),
            actor_user_id: fixture.user,
            tenant_id: Some(candidate.tenant_id),
            action: AuditAction::ApiFlowUpdated,
            target_id: candidate.id.0.to_string(),
            metadata: json!({"case": label}),
            created_at: Utc::now(),
        };

        assert!(
            !fixture
                .flows
                .update_with_audit(&candidate, &entry)
                .await
                .unwrap(),
            "{label} must return false"
        );

        assert_eq!(
            snapshot(&fixture.pool, original.id.0).await,
            before,
            "{label} must preserve all original stored rows"
        );

        let audit_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE id = $1")
            .bind(entry.id.0)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();

        assert_eq!(audit_count, 0, "{label} must not create an audit");
        assert_eq!(fixture.count().await, 1);
    }

    assert!(
        fixture
            .flows
            .find_by_id(missing_id)
            .await
            .unwrap()
            .is_none(),
        "an update must not create a missing flow"
    );
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_audit_failure_preserves_deleted_flow() {
    use application::commands::DeleteApiFlow;
    use application::use_cases::DeleteApiFlowUseCase;
    use domain::shared::types::{AuthenticatedUser, Role, TenantContext};

    async fn snapshot(pool: &PgPool, id: Uuid) -> Option<serde_json::Value> {
        sqlx::query_scalar(
            "SELECT jsonb_build_object(
                'flow', to_jsonb(f),
                'steps', (
                    SELECT COALESCE(
                        jsonb_agg(to_jsonb(s) ORDER BY s.id), '[]'::jsonb
                    )
                    FROM api_flow_steps s WHERE s.api_flow_id = f.id
                ),
                'assertions', (
                    SELECT COALESCE(
                        jsonb_agg(to_jsonb(a) ORDER BY a.id), '[]'::jsonb
                    )
                    FROM monitor_assertions a
                    JOIN api_flow_steps s ON s.id = a.api_flow_step_id
                    WHERE s.api_flow_id = f.id
                )
            ) FROM api_flows f WHERE f.id = $1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .unwrap()
    }

    let fixture = Fixture::new().await;
    let original = fixture.flow().await;
    fixture.flows.save(&original).await.unwrap();

    let before = snapshot(&fixture.pool, original.id.0).await;
    assert!(before.is_some());
    assert_eq!(fixture.count().await, 1);

    let missing_actor = UserId(Uuid::new_v4());
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
        .bind(missing_actor.0)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert!(!exists);

    let authenticated = AuthenticatedUser::new(
        missing_actor,
        Role::Owner,
        TenantContext::with_actor(fixture.tenant, missing_actor),
    );

    let error = DeleteApiFlowUseCase::new(
        fixture.flows.clone(),
        PostgresMonitorRepository::new(fixture.pool.clone()),
    )
    .execute(
        DeleteApiFlow {
            id: original.id,
            monitor_id: original.monitor_id,
        },
        authenticated,
    )
    .await
    .expect_err("audit insertion failure must reject deletion");

    let database_error = error
        .downcast_ref::<sqlx::Error>()
        .expect("original SQLx error must remain accessible")
        .as_database_error()
        .expect("expected an audit foreign-key violation");

    assert_eq!(database_error.code().as_deref(), Some("23503"));
    assert_eq!(
        database_error.constraint(),
        Some("audit_log_actor_user_id_fkey")
    );

    let after = snapshot(&fixture.pool, original.id.0).await;
    let audit_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE tenant_id = $1")
            .bind(fixture.tenant.0)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();

    println!("Flow present after audit failure: {}", after.is_some());
    println!("Original stored rows preserved: {}", before == after);
    println!("Persisted audit entries: {audit_count}");

    assert_eq!(
        before, after,
        "audit failure must roll back deletion of the flow and its children"
    );
    assert_eq!(audit_count, 0);
    assert_eq!(fixture.count().await, 1);
}

#[tokio::test]
#[ignore = "requires dedicated migrated PostgreSQL quota test database"]
async fn postgres_successful_deletion_removes_steps_and_audits_once() {
    use application::commands::DeleteApiFlow;
    use application::use_cases::DeleteApiFlowUseCase;
    use domain::shared::types::{AuthenticatedUser, Role, TenantContext};

    let fixture = Fixture::new().await;
    let original = fixture.flow().await;
    fixture.flows.save(&original).await.unwrap();

    let deletion = DeleteApiFlowUseCase::new(
        fixture.flows.clone(),
        PostgresMonitorRepository::new(fixture.pool.clone()),
    );

    let owner = || {
        AuthenticatedUser::new(
            fixture.user,
            Role::Owner,
            TenantContext::with_actor(fixture.tenant, fixture.user),
        )
    };

    let command = DeleteApiFlow {
        id: original.id,
        monitor_id: original.monitor_id,
    };

    assert!(deletion.execute(command, owner()).await.unwrap());
    assert!(
        fixture
            .flows
            .find_by_id(original.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(fixture.count().await, 0);

    let steps: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM api_flow_steps WHERE api_flow_id = $1")
            .bind(original.id.0)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(steps, 0);

    assert!(
        !deletion.execute(command, owner()).await.unwrap(),
        "repeated deletion must report the flow as absent"
    );

    let audits: Vec<(Uuid, Option<Uuid>, String, String, serde_json::Value)> = sqlx::query_as(
        "SELECT actor_user_id, tenant_id, action, target_id, metadata
             FROM audit_log WHERE tenant_id = $1",
    )
    .bind(fixture.tenant.0)
    .fetch_all(&fixture.pool)
    .await
    .unwrap();

    assert_eq!(audits.len(), 1);
    let (actor, tenant, action, target, metadata) = &audits[0];
    assert_eq!(*actor, fixture.user.0);
    assert_eq!(*tenant, Some(fixture.tenant.0));
    assert_eq!(action, "ApiFlowDeleted");
    assert_eq!(target, &original.id.0.to_string());
    assert_eq!(metadata["monitor_id"], original.monitor_id.0.to_string());

    assert!(
        PostgresMonitorRepository::new(fixture.pool.clone())
            .find_by_id(original.monitor_id)
            .await
            .unwrap()
            .is_some(),
        "deleting a flow must preserve its monitor"
    );

    println!("Deleted flow and child steps. Quota usage: 0.");
    println!("Exactly one deletion audit persisted across two attempts.");
}
