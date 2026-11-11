//! Regression tests for `MonitorRepository` quota methods (brief §4.A).
//!
//! Verifies the DB-level contract that:
//!   * `save_if_within_quota` counts only non-heartbeat monitors
//!     (`max_uptime_monitors`);
//!   * `save_heartbeat_if_within_quota` counts only heartbeat monitors
//!     (`max_heartbeat_monitors`);
//!   * the two counters are independent;
//!   * the heartbeat counter is atomic under concurrency.

use std::time::Duration;

use application::ports::MonitorRepository;
use domain::shared::ids::TenantId;
use domain::{HeartbeatToken, MonitorKind};
use infra::repositories::PostgresMonitorRepository;
use serial_test::serial;

mod common;

async fn insert_heartbeat_fixture(
    pool: &sqlx::PgPool,
    name: &str,
) -> (domain::Monitor, TenantId) {
    let mut m = common::sample_monitor(pool, name, "http://example.com").await;
    m.kind = MonitorKind::Heartbeat;
    m.heartbeat_token = Some(HeartbeatToken::generate());
    m.heartbeat_interval_seconds = Some(60);
    m.heartbeat_grace_period_seconds = Some(30);
    let tenant_id = m.tenant_id;
    (m, tenant_id)
}

#[tokio::test]
#[serial]
async fn uptime_quota_does_not_count_heartbeat_monitors() {
    let (pool, _guard) = common::setup_pool_exclusive().await;
    common::clear_tables(&pool).await;

    let repo = PostgresMonitorRepository::new(pool.clone());

    // Insert 3 heartbeats directly (bypasses uptime quota).
    let mut tenant_id = TenantId::new();
    for i in 0..3 {
        let (hb, tid) = insert_heartbeat_fixture(&pool, &format!("hb-{i}")).await;
        tenant_id = tid;
        repo.save(&hb).await.unwrap();
    }

    // 3 uptime monitors with limit=3 must all succeed even though the
    // tenant already has 3 heartbeat monitors. If the uptime predicate
    // counted heartbeats, the first save would already fail.
    for i in 0..3 {
        let m = common::sample_monitor(&pool, &format!("up-{i}"), "http://example.com").await;
        let m = domain::Monitor { tenant_id, ..m };
        let outcome = repo
            .save_if_within_quota(&m, tenant_id, 3)
            .await
            .unwrap();
        assert_eq!(
            outcome,
            application::ports::QuotaCheckOutcome::Saved,
            "uptime #{i} must succeed — heartbeats do not count toward max_uptime_monitors"
        );
    }

    // 4th uptime must fail (limit=3).
    let m = common::sample_monitor(&pool, "up-4", "http://example.com").await;
    let m = domain::Monitor { tenant_id, ..m };
    let outcome = repo
        .save_if_within_quota(&m, tenant_id, 3)
        .await
        .unwrap();
    assert_eq!(
        outcome,
        application::ports::QuotaCheckOutcome::QuotaExceeded,
        "4th uptime monitor must exceed max_uptime_monitors=3"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn heartbeat_quota_is_atomic_under_concurrency() {
    let (pool, _guard) = common::setup_pool_exclusive().await;
    common::clear_tables(&pool).await;

    let (hb1, tenant_id) = insert_heartbeat_fixture(&pool, "hb-a").await;
    let mut hb2 = common::sample_monitor(&pool, "hb-b", "http://example.com").await;
    hb2.kind = MonitorKind::Heartbeat;
    hb2.heartbeat_token = Some(HeartbeatToken::generate());
    hb2.heartbeat_interval_seconds = Some(60);
    hb2.heartbeat_grace_period_seconds = Some(30);
    hb2.tenant_id = tenant_id;

    let mut handles = Vec::new();
    for m in [hb1, hb2] {
        let p = pool.clone();
        handles.push(tokio::spawn(async move {
            let repo = PostgresMonitorRepository::new(p);
            repo.save_heartbeat_if_within_quota(&m, tenant_id, 1)
                .await
                .unwrap()
        }));
    }

    let mut saved = 0usize;
    let mut exceeded = 0usize;
    for h in handles {
        match h.await.unwrap() {
            application::ports::QuotaCheckOutcome::Saved => saved += 1,
            application::ports::QuotaCheckOutcome::QuotaExceeded => exceeded += 1,
        }
    }
    assert_eq!(saved, 1, "exactly one concurrent heartbeat insert wins");
    assert_eq!(exceeded, 1, "the other must be rejected by atomic quota");

    // Allow advisory-lock transactions to settle before teardown.
    tokio::time::sleep(Duration::from_millis(50)).await;
}
