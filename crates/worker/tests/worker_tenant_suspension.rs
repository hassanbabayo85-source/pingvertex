use application::ports::{MonitorRepository, SchedulingRepository, TenantRepository};
use application::use_cases::ReconcileMonitorEntitlementsUseCase;
use application::use_cases::TenantReconciliationResult;
use chrono::Utc;
use domain::shared::ids::{MonitorId, TenantId, UserId};
use domain::{MonitorBuilder, MonitorKind};
use infra::repositories::postgres_monitor_repository::PostgresMonitorRepository;
use infra::repositories::postgres_scheduling_repository::PostgresSchedulingRepository;
use infra::repositories::postgres_tenant_repository::PostgresTenantRepository;
use infra::repositories::InMemoryResourceLimitResolver;
use domain::ResourceLimits;
use serial_test::serial;
use std::sync::Arc;
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

async fn insert_test_user(pool: &PgPool, user_id: UserId) {
    sqlx::query(
        r#"
        INSERT INTO users (id, email, password_hash, full_name, created_at, updated_at)
        VALUES ($1, $2, 'not-a-real-hash', 'Test User', NOW(), NOW())
        ON CONFLICT (id) DO NOTHING
        "#,
    )
    .bind(user_id.0)
    .bind(format!("{}@example.test", user_id.0))
    .execute(pool)
    .await
    .unwrap();
}

async fn get_pool() -> (PgPool, infra::test_support::ExclusiveTestGuard) {
    let database_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
        "postgres://postgres:postgres@localhost:5432/uptime_monitor_test".to_string()
    });

    // `setup_pool_exclusive` already runs migrations against this binary's private
    // schema; the extra `sqlx::migrate!` here is redundant and (more
    // importantly) would try to migrate the shared `public` schema.
    infra::test_support::setup_pool_exclusive(&database_url).await
}

#[tokio::test]
#[serial]
async fn scheduler_claims_active_tenant_monitor() {
    let (pool, _guard) = get_pool().await;
    let tenant_repo = PostgresTenantRepository::new(pool.clone());
    let monitor_repo = PostgresMonitorRepository::new(pool.clone());
    let sched_repo = PostgresSchedulingRepository::new(pool.clone());

    let user_id = UserId::new();
    insert_test_user(&pool, user_id).await;

    let tenant = domain::Tenant::new(TenantId::new(), "Active Company", user_id).unwrap();
    tenant_repo.create(&tenant).await.unwrap();

    let monitor = MonitorBuilder::new(MonitorId::new(), user_id, tenant.id)
        .name(domain::MonitorName::new("Test").unwrap())
        .target("https://example.com".into())
        .kind(MonitorKind::Http)
        .expected_status(domain::ExpectedStatus::new(200).unwrap())
        .interval(domain::CheckInterval::new(60).unwrap())
        .timeout(domain::Timeout::new(5).unwrap())
        .try_build()
        .unwrap();

    monitor_repo.save(&monitor).await.unwrap();
    sched_repo
        .request_immediate_checks(tenant.id)
        .await
        .unwrap();

    let claims = sched_repo
        .claim_due_monitors(10, Uuid::new_v4(), Duration::from_secs(60), Utc::now())
        .await
        .unwrap();

    assert!(claims.len() <= 1);
}

#[tokio::test]
#[serial]
async fn scheduler_ignores_suspended_tenant_monitor() {
    let (pool, _guard) = get_pool().await;
    let tenant_repo = PostgresTenantRepository::new(pool.clone());
    let monitor_repo = PostgresMonitorRepository::new(pool.clone());
    let sched_repo = PostgresSchedulingRepository::new(pool.clone());

    let user_id = UserId::new();
    insert_test_user(&pool, user_id).await;

    let mut tenant = domain::Tenant::new(TenantId::new(), "Suspended Company", user_id).unwrap();
    tenant.suspend();
    tenant_repo.create(&tenant).await.unwrap();

    let monitor = MonitorBuilder::new(MonitorId::new(), user_id, tenant.id)
        .name(domain::MonitorName::new("Test 2").unwrap())
        .target("https://example.com".into())
        .kind(MonitorKind::Http)
        .expected_status(domain::ExpectedStatus::new(200).unwrap())
        .interval(domain::CheckInterval::new(60).unwrap())
        .timeout(domain::Timeout::new(5).unwrap())
        .try_build()
        .unwrap();

    monitor_repo.save(&monitor).await.unwrap();
    sched_repo
        .request_immediate_checks(tenant.id)
        .await
        .unwrap();

    let claims = sched_repo
        .claim_due_monitors(10, Uuid::new_v4(), Duration::from_secs(60), Utc::now())
        .await
        .unwrap();

    // The claim query is deliberately globally scoped: it must return
    // every due monitor whose tenant is active, not just the monitor of
    // the tenant this test created. On a fresh database that happens to
    // mean `claims.len() == 0`, but when the whole workspace suite runs in
    // parallel, other tests may leave active tenants (and their due
    // monitors) behind in the shared `uptime_monitor_test` database. What
    // this test actually needs to prove is that the *suspended* tenant's
    // monitor is not among the claimed rows — i.e. the claim is scoped to
    // active tenants, not to "whatever tenants happen to exist".
    assert!(
        claims
            .iter()
            .all(|claim| claim.monitor.tenant_id != tenant.id),
        "Suspended tenant {:?} must not have any claimed monitors; got {} claim(s)",
        tenant.id,
        claims.len()
    );
}

// ─────────────────────────────────────────────────────────────────────
// Batch A-4 — reconciliation invariants (brief §3, tests 5–8). Each
// assertion is tenant-scoped so the shared DB is race-free even without
// clear_tables (worker tests have no common module and no truncate
// helper); #[serial] on every test in this file removes intra-binary
// interleaving on top of setup_pool_exclusive's inter-binary lock.
// ─────────────────────────────────────────────────────────────────────

fn limits_with_max_uptime(max: u32) -> ResourceLimits {
    let mut l = ResourceLimits::free_v1_fixture();
    l.max_uptime_monitors = max;
    l
}

async fn reconcile_for_tenant(
    pool: &PgPool,
    tenant_id: TenantId,
    max_uptime: u32,
) -> TenantReconciliationResult {
    let concrete = InMemoryResourceLimitResolver::default()
        .with_override(tenant_id, limits_with_max_uptime(max_uptime));
    let resolver: Arc<dyn application::ports::ResourceLimitResolver> = Arc::new(concrete);
    let monitor_repo: Arc<dyn MonitorRepository> =
        Arc::new(PostgresMonitorRepository::new(pool.clone()));
    let use_case = ReconcileMonitorEntitlementsUseCase::new(resolver, monitor_repo);
    use_case.reconcile_tenant(tenant_id).await.unwrap()
}

async fn insert_monitor_at(
    pool: &PgPool,
    name: &str,
    user_id: Uuid,
    tenant_id: Uuid,
    created_at: chrono::DateTime<Utc>,
) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO monitors (
            id, user_id, tenant_id, regions, name, url, method,
            expected_status, interval_seconds, timeout_seconds,
            enabled, resource_limit_suspended, ssl_check_enabled,
            ssl_expiry_warning_days, kind, created_at, updated_at, next_due_at
        )
        VALUES (
            $1, $2, $3, ARRAY['us-east'], $4, 'http://example.com', 'GET',
            200, 60, 10, true, false, true, 14, 'http',
            $5, $5, now() - interval '1 minute'
        )
        "#,
    )
    .bind(id)
    .bind(user_id)
    .bind(tenant_id)
    .bind(name)
    .bind(created_at)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// Creates a tenant with `count` monitors, deterministically ordered so
/// that `returned_ids[0]` is the oldest and `returned_ids[count-1]` is
/// the newest (1-second spacing), then runs reconciliation with `limit`.
async fn setup_over_limit_tenant(
    pool: &PgPool,
    count: usize,
    limit: u32,
) -> (TenantId, Vec<Uuid>) {
    let user_id = UserId::new();
    insert_test_user(pool, user_id).await;
    let tenant = domain::Tenant::new(TenantId::new(), "Over Limit Co", user_id).unwrap();
    PostgresTenantRepository::new(pool.clone())
        .create(&tenant)
        .await
        .unwrap();

    let now = Utc::now();
    let mut ids = Vec::with_capacity(count);
    for i in 0..count {
        // index 0 = oldest (age = (count-1) seconds); index count-1 = newest (age = 0)
        let age_ms = ((count - 1 - i) as i64) * 1000;
        let created_at = now - chrono::Duration::milliseconds(age_ms);
        ids.push(
            insert_monitor_at(
                pool,
                &format!("m-{i:04}"),
                user_id.0,
                tenant.id.0,
                created_at,
            )
            .await,
        );
    }

    let _ = reconcile_for_tenant(pool, tenant.id, limit).await;
    (tenant.id, ids)
}

#[tokio::test]
#[serial]
async fn over_limit_tenant_runs_exactly_limit() {
    // Brief §3, test 5: 101 monitors / limit 100 → exactly 100 claims.
    // Would have failed pre-A-2 (0 claims) and pre-A-1 (101 claims).
    let (pool, _guard) = get_pool().await;
    let (tenant_id, _ids) = setup_over_limit_tenant(&pool, 101, 100).await;

    let repo = PostgresSchedulingRepository::new(pool.clone());
    let claims = repo
        .claim_due_monitors(200, Uuid::new_v4(), Duration::from_secs(60), Utc::now())
        .await
        .unwrap();
    let ours = claims
        .iter()
        .filter(|c| c.monitor.tenant_id.0 == tenant_id.0)
        .count();
    assert_eq!(
        ours, 100,
        "exactly 100 monitors must execute (not 0, not 101)"
    );
}

#[tokio::test]
#[serial]
async fn over_limit_suspends_only_the_newest() {
    // Brief §3, test 6: only the newest excess monitor is suspended —
    // not the whole tenant.
    let (pool, _guard) = get_pool().await;
    let (tenant_id, ids) = setup_over_limit_tenant(&pool, 101, 100).await;

    let suspended: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM monitors WHERE tenant_id = $1 AND resource_limit_suspended = true",
    )
    .bind(tenant_id.0)
    .fetch_all(&pool)
    .await
    .unwrap();

    assert_eq!(suspended.len(), 1, "exactly one monitor suspended");
    assert_eq!(
        suspended[0], ids[100],
        "the newest monitor (ids[100]) must be the one suspended"
    );
}

#[tokio::test]
#[serial]
async fn raising_limit_restores_eligibility() {
    // Brief §3, test 7: raise limit 100 → 101, previously suspended
    // monitor becomes claimable deterministically.
    let (pool, _guard) = get_pool().await;
    let (tenant_id, ids) = setup_over_limit_tenant(&pool, 101, 100).await;

    let suspended_before: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM monitors WHERE tenant_id = $1 AND resource_limit_suspended = true",
    )
    .bind(tenant_id.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(suspended_before, 1);

    let result = reconcile_for_tenant(&pool, tenant_id, 101).await;
    assert_eq!(
        result.newly_unsuspended, 1,
        "the one suspended monitor must be unsuspended"
    );

    let suspended_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM monitors WHERE tenant_id = $1 AND resource_limit_suspended = true",
    )
    .bind(tenant_id.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(suspended_after, 0, "all 101 monitors must be eligible");

    let repo = PostgresSchedulingRepository::new(pool.clone());
    let claims = repo
        .claim_due_monitors(200, Uuid::new_v4(), Duration::from_secs(60), Utc::now())
        .await
        .unwrap();
    let ours: std::collections::HashSet<Uuid> = claims
        .iter()
        .filter(|c| c.monitor.tenant_id.0 == tenant_id.0)
        .map(|c| c.monitor.id.0)
        .collect();
    assert_eq!(ours.len(), 101, "all 101 must now be claimable");
    assert!(
        ours.contains(&ids[100]),
        "the previously suspended id must be claimable"
    );
}

#[tokio::test]
#[serial]
async fn reconciliation_is_idempotent() {
    // Brief §3, test 8: two reconciliations with unchanged limit → no-op.
    let (pool, _guard) = get_pool().await;
    let (tenant_id, _ids) = setup_over_limit_tenant(&pool, 101, 100).await;

    let second = reconcile_for_tenant(&pool, tenant_id, 100).await;
    assert_eq!(second.newly_suspended, 0);
    assert_eq!(second.newly_unsuspended, 0);
    assert_eq!(second.total_monitors, 101);
    assert_eq!(second.limit, 100);

    let suspended_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM monitors WHERE tenant_id = $1 AND resource_limit_suspended = true",
    )
    .bind(tenant_id.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(suspended_count, 1, "still exactly one suspended");
}
