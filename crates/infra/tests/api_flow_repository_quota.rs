//! Regression tests for tenant-scoped API flow quota enforcement.

use std::sync::Arc;

use application::ports::ApiFlowRepository;
use application::ports::api_flow_repository::ApiFlowQuotaOutcome;
use domain::HttpMethod;
use domain::entities::{ApiFlow, ApiFlowStep};
use domain::shared::ids::{ApiFlowId, MonitorId, TenantId};
use domain::value_objects::FlowStepName;
use infra::InMemoryApiFlowRepository;
use tokio::sync::Barrier;

fn make_flow(tenant_id: TenantId) -> ApiFlow {
    let step = ApiFlowStep::new(
        1,
        FlowStepName::new("Health check".to_string()).unwrap(),
        HttpMethod::Get,
        "https://example.com/health".to_string(),
        vec![],
        None,
        vec![],
        vec![],
    )
    .unwrap();

    ApiFlow::new(ApiFlowId::new(), MonitorId::new(), tenant_id, vec![step]).unwrap()
}

#[tokio::test]
async fn empty_repository_has_zero_usage() {
    let repo = InMemoryApiFlowRepository::new();
    let tenant = TenantId::new();

    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 0);
}

#[tokio::test]
async fn saves_flow_below_quota() {
    let repo = InMemoryApiFlowRepository::new();
    let tenant = TenantId::new();
    let flow = make_flow(tenant);

    let result = repo.save_if_within_quota(&flow, 2).await.unwrap();

    assert!(matches!(result, ApiFlowQuotaOutcome::Saved));
    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);

    let stored = repo.find_by_id(flow.id).await.unwrap().unwrap();

    assert_eq!(stored.id, flow.id);
    assert_eq!(stored.tenant_id, tenant);
    assert_eq!(stored.monitor_id, flow.monitor_id);
    assert_eq!(stored.steps().len(), 1);
}

#[tokio::test]
async fn rejects_creation_at_exact_quota() {
    let repo = InMemoryApiFlowRepository::new();
    let tenant = TenantId::new();

    for _ in 0..3 {
        let flow = make_flow(tenant);

        assert!(matches!(
            repo.save_if_within_quota(&flow, 3).await.unwrap(),
            ApiFlowQuotaOutcome::Saved
        ));
    }

    let extra = make_flow(tenant);

    assert!(matches!(
        repo.save_if_within_quota(&extra, 3).await.unwrap(),
        ApiFlowQuotaOutcome::QuotaExceeded { current: 3 }
    ));

    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 3);
    assert!(repo.find_by_id(extra.id).await.unwrap().is_none());
}

#[tokio::test]
async fn zero_quota_rejects_creation() {
    let repo = InMemoryApiFlowRepository::new();
    let tenant = TenantId::new();
    let flow = make_flow(tenant);

    assert!(matches!(
        repo.save_if_within_quota(&flow, 0).await.unwrap(),
        ApiFlowQuotaOutcome::QuotaExceeded { current: 0 }
    ));

    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 0);
    assert!(repo.find_by_id(flow.id).await.unwrap().is_none());
}

#[tokio::test]
async fn tenant_quotas_are_independent() {
    let repo = InMemoryApiFlowRepository::new();

    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();

    let first_a = make_flow(tenant_a);
    let second_a = make_flow(tenant_a);
    let first_b = make_flow(tenant_b);

    assert!(matches!(
        repo.save_if_within_quota(&first_a, 1).await.unwrap(),
        ApiFlowQuotaOutcome::Saved
    ));

    assert!(matches!(
        repo.save_if_within_quota(&second_a, 1).await.unwrap(),
        ApiFlowQuotaOutcome::QuotaExceeded { current: 1 }
    ));

    assert!(matches!(
        repo.save_if_within_quota(&first_b, 1).await.unwrap(),
        ApiFlowQuotaOutcome::Saved
    ));

    assert_eq!(repo.count_for_tenant(tenant_a).await.unwrap(), 1);
    assert_eq!(repo.count_for_tenant(tenant_b).await.unwrap(), 1);

    assert!(repo.find_by_id(second_a.id).await.unwrap().is_none());
    assert!(repo.find_by_id(first_b.id).await.unwrap().is_some());
}

#[tokio::test]
async fn rejected_creation_leaves_no_persisted_flow() {
    let repo = InMemoryApiFlowRepository::new();
    let tenant = TenantId::new();

    let original = make_flow(tenant);
    let rejected = make_flow(tenant);

    assert!(matches!(
        repo.save_if_within_quota(&original, 1).await.unwrap(),
        ApiFlowQuotaOutcome::Saved
    ));

    assert!(matches!(
        repo.save_if_within_quota(&rejected, 1).await.unwrap(),
        ApiFlowQuotaOutcome::QuotaExceeded { current: 1 }
    ));

    assert!(repo.find_by_id(rejected.id).await.unwrap().is_none());

    assert!(
        repo.find_by_monitor_id(rejected.monitor_id)
            .await
            .unwrap()
            .is_none()
    );

    assert!(repo.find_by_id(original.id).await.unwrap().is_some());
    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);
}

#[tokio::test]
async fn tenant_deletion_restores_quota_capacity() {
    let repo = InMemoryApiFlowRepository::new();
    let tenant = TenantId::new();

    let original = make_flow(tenant);
    let replacement = make_flow(tenant);

    assert!(matches!(
        repo.save_if_within_quota(&original, 1).await.unwrap(),
        ApiFlowQuotaOutcome::Saved
    ));

    assert!(matches!(
        repo.save_if_within_quota(&replacement, 1).await.unwrap(),
        ApiFlowQuotaOutcome::QuotaExceeded { current: 1 }
    ));

    assert!(repo.delete_for_tenant(original.id, tenant).await.unwrap());
    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 0);

    assert!(matches!(
        repo.save_if_within_quota(&replacement, 1).await.unwrap(),
        ApiFlowQuotaOutcome::Saved
    ));

    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);
    assert!(repo.find_by_id(original.id).await.unwrap().is_none());
}

#[tokio::test]
async fn cross_tenant_deletion_cannot_release_capacity() {
    let repo = InMemoryApiFlowRepository::new();

    let owner = TenantId::new();
    let other = TenantId::new();
    let flow = make_flow(owner);

    assert!(matches!(
        repo.save_if_within_quota(&flow, 1).await.unwrap(),
        ApiFlowQuotaOutcome::Saved
    ));

    assert!(!repo.delete_for_tenant(flow.id, other).await.unwrap());

    assert_eq!(repo.count_for_tenant(owner).await.unwrap(), 1);
    assert_eq!(repo.count_for_tenant(other).await.unwrap(), 0);
    assert!(repo.find_by_id(flow.id).await.unwrap().is_some());

    let extra = make_flow(owner);

    assert!(matches!(
        repo.save_if_within_quota(&extra, 1).await.unwrap(),
        ApiFlowQuotaOutcome::QuotaExceeded { current: 1 }
    ));
}

#[tokio::test]
async fn lowered_quota_preserves_existing_flows_and_rejects_new_ones() {
    let repo = InMemoryApiFlowRepository::new();
    let tenant = TenantId::new();
    let mut originals = Vec::new();

    for _ in 0..3 {
        let flow = make_flow(tenant);

        assert!(matches!(
            repo.save_if_within_quota(&flow, 3).await.unwrap(),
            ApiFlowQuotaOutcome::Saved
        ));

        originals.push(flow.id);
    }

    let extra = make_flow(tenant);

    assert!(matches!(
        repo.save_if_within_quota(&extra, 1).await.unwrap(),
        ApiFlowQuotaOutcome::QuotaExceeded { current: 3 }
    ));

    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 3);

    for id in originals {
        assert!(repo.find_by_id(id).await.unwrap().is_some());
    }

    assert!(repo.find_by_id(extra.id).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creations_never_exceed_tenant_quota() {
    const LIMIT: u32 = 5;
    const ATTEMPTS: usize = 100;

    let repo = Arc::new(InMemoryApiFlowRepository::new());
    let tenant = TenantId::new();
    let barrier = Arc::new(Barrier::new(ATTEMPTS));

    let mut tasks = Vec::with_capacity(ATTEMPTS);

    for _ in 0..ATTEMPTS {
        let repo = Arc::clone(&repo);
        let barrier = Arc::clone(&barrier);
        let flow = make_flow(tenant);

        tasks.push(tokio::spawn(async move {
            barrier.wait().await;

            let result = repo.save_if_within_quota(&flow, LIMIT).await.unwrap();

            (flow.id, result)
        }));
    }

    let mut saved = 0usize;
    let mut rejected = 0usize;

    for task in tasks {
        let (id, outcome) = task.await.expect("quota task must complete");

        match outcome {
            ApiFlowQuotaOutcome::Saved => {
                saved += 1;
                assert!(repo.find_by_id(id).await.unwrap().is_some());
            }
            ApiFlowQuotaOutcome::QuotaExceeded { current } => {
                assert_eq!(current, u64::from(LIMIT));
                rejected += 1;
                assert!(repo.find_by_id(id).await.unwrap().is_none());
            }
        }
    }

    assert_eq!(saved, LIMIT as usize);
    assert_eq!(rejected, ATTEMPTS - LIMIT as usize);
    assert_eq!(
        repo.count_for_tenant(tenant).await.unwrap(),
        u64::from(LIMIT)
    );
}

fn another_flow_for_monitor(original: &ApiFlow) -> ApiFlow {
    let step = ApiFlowStep::new(
        1,
        FlowStepName::new("Replacement step".to_string()).unwrap(),
        HttpMethod::Get,
        "https://example.com/replacement".to_string(),
        vec![],
        None,
        vec![],
        vec![],
    )
    .unwrap();

    ApiFlow::new(
        ApiFlowId::new(),
        original.monitor_id,
        original.tenant_id,
        vec![step],
    )
    .unwrap()
}

#[tokio::test]
async fn ordinary_save_rejects_duplicate_monitor_flow() {
    use application::ports::api_flow_repository::ApiFlowAlreadyExists;

    let repo = InMemoryApiFlowRepository::new();
    let tenant = TenantId::new();

    let original = make_flow(tenant);
    let duplicate = another_flow_for_monitor(&original);

    repo.save(&original).await.unwrap();

    let error = repo.save(&duplicate).await.unwrap_err();

    assert!(error.is::<ApiFlowAlreadyExists>());
    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);
    assert!(repo.find_by_id(duplicate.id).await.unwrap().is_none());
}

#[tokio::test]
async fn quota_save_rejects_duplicate_monitor_flow() {
    use application::ports::api_flow_repository::ApiFlowAlreadyExists;

    let repo = InMemoryApiFlowRepository::new();
    let tenant = TenantId::new();

    let original = make_flow(tenant);
    let duplicate = another_flow_for_monitor(&original);

    assert_eq!(
        repo.save_if_within_quota(&original, 10).await.unwrap(),
        ApiFlowQuotaOutcome::Saved
    );

    let error = repo.save_if_within_quota(&duplicate, 10).await.unwrap_err();

    assert!(error.is::<ApiFlowAlreadyExists>());
    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);
    assert!(repo.find_by_id(duplicate.id).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_duplicate_creations_persist_exactly_one_flow() {
    use application::ports::api_flow_repository::ApiFlowAlreadyExists;

    const ATTEMPTS: usize = 100;

    let repo = Arc::new(InMemoryApiFlowRepository::new());
    let tenant = TenantId::new();
    let template = make_flow(tenant);
    let barrier = Arc::new(Barrier::new(ATTEMPTS));

    let mut tasks = Vec::with_capacity(ATTEMPTS);

    for _ in 0..ATTEMPTS {
        let repo = Arc::clone(&repo);
        let barrier = Arc::clone(&barrier);
        let flow = another_flow_for_monitor(&template);

        tasks.push(tokio::spawn(async move {
            barrier.wait().await;

            let result = repo.save_if_within_quota(&flow, 200).await;

            (flow.id, result)
        }));
    }

    let mut saved = 0usize;
    let mut duplicates = 0usize;

    for task in tasks {
        let (id, result) = task.await.expect("duplicate creation task failed");

        match result {
            Ok(ApiFlowQuotaOutcome::Saved) => {
                saved += 1;
                assert!(repo.find_by_id(id).await.unwrap().is_some());
            }
            Ok(ApiFlowQuotaOutcome::QuotaExceeded { .. }) => {
                panic!("unexpected quota rejection");
            }
            Err(error) => {
                assert!(error.is::<ApiFlowAlreadyExists>());
                duplicates += 1;
                assert!(repo.find_by_id(id).await.unwrap().is_none());
            }
        }
    }

    assert_eq!(saved, 1);
    assert_eq!(duplicates, ATTEMPTS - 1);
    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);

    let stored = repo
        .find_by_monitor_id(template.monitor_id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(stored.monitor_id, template.monitor_id);
    assert_eq!(stored.tenant_id, tenant);
}

#[tokio::test]
async fn duplicate_rejection_preserves_original_flow() {
    use application::ports::api_flow_repository::ApiFlowAlreadyExists;

    let repo = InMemoryApiFlowRepository::new();
    let tenant = TenantId::new();

    let original = make_flow(tenant);
    let duplicate = another_flow_for_monitor(&original);

    repo.save(&original).await.unwrap();

    let error = repo.save_if_within_quota(&duplicate, 10).await.unwrap_err();

    assert!(error.is::<ApiFlowAlreadyExists>());

    let stored = repo
        .find_by_monitor_id(original.monitor_id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(stored.id, original.id);
    assert_eq!(stored.monitor_id, original.monitor_id);
    assert_eq!(stored.tenant_id, original.tenant_id);
    assert_eq!(stored.steps(), original.steps());
    assert_eq!(stored.created_at, original.created_at);
    assert_eq!(stored.updated_at, original.updated_at);

    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);
    assert!(repo.find_by_id(duplicate.id).await.unwrap().is_none());
}

#[tokio::test]
async fn duplicate_takes_precedence_over_exhausted_quota() {
    use application::ports::api_flow_repository::ApiFlowAlreadyExists;

    let repo = InMemoryApiFlowRepository::new();
    let tenant = TenantId::new();

    let original = make_flow(tenant);
    let duplicate = another_flow_for_monitor(&original);
    let unrelated = make_flow(tenant);

    assert_eq!(
        repo.save_if_within_quota(&original, 1).await.unwrap(),
        ApiFlowQuotaOutcome::Saved
    );

    for limit in [1, 0] {
        let result = repo.save_if_within_quota(&duplicate, limit).await;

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
            repo.save_if_within_quota(&unrelated, limit).await.unwrap(),
            ApiFlowQuotaOutcome::QuotaExceeded { current: 1 }
        );

        assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);

        assert!(repo.find_by_id(duplicate.id).await.unwrap().is_none());
        assert!(repo.find_by_id(unrelated.id).await.unwrap().is_none());

        let stored = repo
            .find_by_monitor_id(original.monitor_id)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(stored.id, original.id);
        assert_eq!(stored.tenant_id, tenant);
    }
}

#[tokio::test]
async fn audit_failure_preserves_flow_storage_and_allows_retry() {
    use application::ports::AuditLogEntryRepository;
    use chrono::Utc;
    use domain::{AuditAction, AuditLogEntry, AuditLogEntryId, UserId};
    use infra::InMemoryAuditLogEntryRepository;
    use serde_json::json;
    use uuid::Uuid;

    let audit = InMemoryAuditLogEntryRepository::new();

    let repo = InMemoryApiFlowRepository::with_audit_repository(audit.clone());

    let tenant = TenantId::new();
    let actor = UserId(Uuid::new_v4());
    let limit = 2;

    let first_flow = make_flow(tenant);
    let second_flow = make_flow(tenant);

    assert_ne!(first_flow.id, second_flow.id);
    assert_ne!(first_flow.monitor_id, second_flow.monitor_id);

    let first_entry = AuditLogEntry {
        id: AuditLogEntryId::new(),
        actor_user_id: actor,
        tenant_id: Some(tenant),
        action: AuditAction::ApiFlowCreated,
        target_id: first_flow.id.0.to_string(),
        metadata: json!({
            "monitor_id": first_flow.monitor_id.0.to_string(),
            "steps": first_flow.steps().len(),
        }),
        created_at: Utc::now(),
    };

    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 0);
    assert!(audit.list_by_tenant(tenant).await.unwrap().is_empty());

    // Establish a valid flow and its corresponding audit entry.
    let first_result = repo
        .save_with_audit_if_within_quota(&first_flow, limit, &first_entry)
        .await
        .expect("initial audited creation must succeed");

    assert_eq!(first_result, ApiFlowQuotaOutcome::Saved);
    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);

    let original_entries = audit.list_by_tenant(tenant).await.unwrap();

    assert_eq!(original_entries.len(), 1);
    assert_eq!(original_entries[0], first_entry);

    // The second flow is valid and quota remains available.
    // Reusing the audit identifier forces audit storage to reject it.
    let conflicting_entry = AuditLogEntry {
        target_id: second_flow.id.0.to_string(),
        metadata: json!({
            "monitor_id": second_flow.monitor_id.0.to_string(),
            "steps": second_flow.steps().len(),
        }),
        created_at: Utc::now(),
        ..first_entry.clone()
    };

    assert_eq!(conflicting_entry.id, first_entry.id);
    assert_ne!(conflicting_entry.target_id, first_entry.target_id);

    let error = repo
        .save_with_audit_if_within_quota(&second_flow, limit, &conflicting_entry)
        .await
        .expect_err("duplicate audit identifier must reject creation");

    assert_eq!(
        error.to_string(),
        "duplicate audit entry identifier",
        "failure must originate from audit storage"
    );

    let usage_after_failure = repo.count_for_tenant(tenant).await.unwrap();

    let entries_after_failure = audit.list_by_tenant(tenant).await.unwrap();

    println!("Flows after audit failure: {usage_after_failure}");
    println!(
        "Audit entries after failure: {}",
        entries_after_failure.len()
    );

    assert_eq!(
        usage_after_failure, 1,
        "failed creation must not consume quota"
    );

    assert_eq!(
        entries_after_failure, original_entries,
        "failed creation must preserve existing audit entries"
    );

    assert!(
        repo.find_by_id(second_flow.id).await.unwrap().is_none(),
        "failed creation must not persist the second flow"
    );

    assert!(
        repo.find_by_monitor_id(second_flow.monitor_id)
            .await
            .unwrap()
            .is_none(),
        "failed creation must not occupy the second monitor"
    );

    let preserved_flow = repo
        .find_by_id(first_flow.id)
        .await
        .unwrap()
        .expect("original flow must remain available");

    assert_eq!(preserved_flow.id, first_flow.id);
    assert_eq!(preserved_flow.monitor_id, first_flow.monitor_id);
    assert_eq!(preserved_flow.tenant_id, tenant);
    assert_eq!(preserved_flow.steps().len(), first_flow.steps().len());

    // Retry the same rejected flow with a fresh audit identifier.
    let retry_entry = AuditLogEntry {
        id: AuditLogEntryId::new(),
        ..conflicting_entry
    };

    assert_ne!(retry_entry.id, first_entry.id);

    let retry_result = repo
        .save_with_audit_if_within_quota(&second_flow, limit, &retry_entry)
        .await
        .expect("retry with a fresh audit identifier must succeed");

    assert_eq!(retry_result, ApiFlowQuotaOutcome::Saved);

    let final_usage = repo.count_for_tenant(tenant).await.unwrap();
    let final_entries = audit.list_by_tenant(tenant).await.unwrap();

    println!("Flows after successful retry: {final_usage}");
    println!(
        "Audit entries after successful retry: {}",
        final_entries.len()
    );

    assert_eq!(
        final_usage, 2,
        "retry must consume exactly one additional quota slot"
    );

    assert_eq!(
        final_entries.len(),
        2,
        "exactly two successful creations must be audited"
    );

    assert!(final_entries.contains(&first_entry));
    assert!(final_entries.contains(&retry_entry));

    let retried_flow = repo
        .find_by_id(second_flow.id)
        .await
        .unwrap()
        .expect("retried flow must be persisted");

    assert_eq!(retried_flow.id, second_flow.id);
    assert_eq!(retried_flow.monitor_id, second_flow.monitor_id);
    assert_eq!(retried_flow.tenant_id, tenant);
}

#[tokio::test]
async fn update_audit_failure_preserves_original_flow_and_allows_retry() {
    use application::ports::AuditLogEntryRepository;
    use chrono::Utc;
    use domain::{AuditAction, AuditLogEntry, AuditLogEntryId, UserId};
    use infra::InMemoryAuditLogEntryRepository;
    use serde_json::json;
    use uuid::Uuid;

    let audit = InMemoryAuditLogEntryRepository::new();
    let repo = InMemoryApiFlowRepository::with_audit_repository(audit.clone());
    let tenant = TenantId::new();
    let original = make_flow(tenant);
    repo.save(&original).await.unwrap();

    let existing_entry = AuditLogEntry {
        id: AuditLogEntryId::new(),
        actor_user_id: UserId(Uuid::new_v4()),
        tenant_id: Some(tenant),
        action: AuditAction::ApiFlowUpdated,
        target_id: original.id.0.to_string(),
        metadata: json!({"reason": "existing audit history"}),
        created_at: Utc::now(),
    };
    audit.create(&existing_entry).await.unwrap();

    let mut replacement = original.clone();
    replacement.steps[0].url_template = "https://example.com/updated-in-memory".into();
    replacement.updated_at = shared::time::utc_now();

    let conflicting_entry = AuditLogEntry {
        metadata: json!({
            "monitor_id": original.monitor_id.0.to_string(),
            "steps": replacement.steps().len(),
        }),
        ..existing_entry.clone()
    };

    let before_audit = audit.list_by_tenant(tenant).await.unwrap();

    let error = repo
        .update_with_audit(&replacement, &conflicting_entry)
        .await
        .expect_err("duplicate audit identifier must reject update");

    assert_eq!(error.to_string(), "duplicate audit entry identifier");

    let preserved = repo.find_by_id(original.id).await.unwrap().unwrap();
    assert_eq!(preserved.id, original.id);
    assert_eq!(preserved.monitor_id, original.monitor_id);
    assert_eq!(preserved.tenant_id, original.tenant_id);
    assert_eq!(preserved.created_at, original.created_at);
    assert_eq!(preserved.updated_at, original.updated_at);
    assert_eq!(
        preserved.steps()[0].url_template,
        original.steps()[0].url_template
    );
    assert_eq!(audit.list_by_tenant(tenant).await.unwrap(), before_audit);
    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);

    let retry_entry = AuditLogEntry {
        id: AuditLogEntryId::new(),
        ..conflicting_entry
    };

    assert!(
        repo.update_with_audit(&replacement, &retry_entry)
            .await
            .expect("retry with a fresh audit identifier must succeed")
    );

    let stored = repo.find_by_id(original.id).await.unwrap().unwrap();
    assert_eq!(
        stored.steps()[0].url_template,
        replacement.steps()[0].url_template
    );
    assert_eq!(stored.created_at, original.created_at);
    assert_eq!(stored.updated_at, replacement.updated_at);
    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);

    let final_audit = audit.list_by_tenant(tenant).await.unwrap();
    assert_eq!(final_audit.len(), before_audit.len() + 1);
    assert!(final_audit.contains(&existing_entry));
    assert!(final_audit.contains(&retry_entry));

    println!("Audit failure preserved the original flow and audit history.");
    println!("Retry persisted the update and exactly one additional audit.");
}

#[tokio::test]
async fn audited_update_rejects_missing_or_mismatched_flow() {
    use application::ports::AuditLogEntryRepository;
    use chrono::Utc;
    use domain::{AuditAction, AuditLogEntry, AuditLogEntryId, UserId};
    use infra::InMemoryAuditLogEntryRepository;
    use serde_json::json;
    use uuid::Uuid;

    let audit = InMemoryAuditLogEntryRepository::new();
    let repo = InMemoryApiFlowRepository::with_audit_repository(audit.clone());
    let tenant = TenantId::new();
    let original = make_flow(tenant);
    repo.save(&original).await.unwrap();

    let mut missing = original.clone();
    missing.id = ApiFlowId::new();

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
            actor_user_id: UserId(Uuid::new_v4()),
            tenant_id: Some(candidate.tenant_id),
            action: AuditAction::ApiFlowUpdated,
            target_id: candidate.id.0.to_string(),
            metadata: json!({"case": label}),
            created_at: Utc::now(),
        };

        assert!(
            !repo.update_with_audit(&candidate, &entry).await.unwrap(),
            "{label} must return false"
        );

        let stored = repo.find_by_id(original.id).await.unwrap().unwrap();
        assert_eq!(stored.id, original.id);
        assert_eq!(stored.tenant_id, original.tenant_id);
        assert_eq!(stored.monitor_id, original.monitor_id);
        assert_eq!(stored.created_at, original.created_at);
        assert_eq!(stored.updated_at, original.updated_at);
        assert_eq!(stored.steps()[0].id, original.steps()[0].id);
        assert_eq!(
            stored.steps()[0].url_template,
            original.steps()[0].url_template
        );
        assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);
        assert!(
            audit
                .list_by_tenant(candidate.tenant_id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    assert!(repo.find_by_id(ApiFlowId::new()).await.unwrap().is_none());
    assert!(audit.list_by_tenant(tenant).await.unwrap().is_empty());
}

#[tokio::test]
async fn deletion_audit_failure_preserves_flow_and_allows_retry() {
    use application::ports::AuditLogEntryRepository;
    use chrono::Utc;
    use domain::{AuditAction, AuditLogEntry, AuditLogEntryId, UserId};
    use infra::InMemoryAuditLogEntryRepository;
    use serde_json::json;
    use uuid::Uuid;

    let audit = InMemoryAuditLogEntryRepository::new();
    let repo = InMemoryApiFlowRepository::with_audit_repository(audit.clone());
    let tenant = TenantId::new();
    let original = make_flow(tenant);
    repo.save(&original).await.unwrap();

    let existing_entry = AuditLogEntry {
        id: AuditLogEntryId::new(),
        actor_user_id: UserId(Uuid::new_v4()),
        tenant_id: Some(tenant),
        action: AuditAction::ApiFlowDeleted,
        target_id: original.id.0.to_string(),
        metadata: json!({"reason": "existing audit history"}),
        created_at: Utc::now(),
    };
    audit.create(&existing_entry).await.unwrap();
    let audit_before = audit.list_by_tenant(tenant).await.unwrap();

    let error = repo
        .delete_with_audit(&original, &existing_entry)
        .await
        .expect_err("duplicate audit identifier must reject deletion");
    assert_eq!(error.to_string(), "duplicate audit entry identifier");

    let preserved = repo.find_by_id(original.id).await.unwrap().unwrap();
    assert_eq!(preserved.id, original.id);
    assert_eq!(preserved.tenant_id, original.tenant_id);
    assert_eq!(preserved.monitor_id, original.monitor_id);
    assert_eq!(preserved.created_at, original.created_at);
    assert_eq!(preserved.updated_at, original.updated_at);
    assert_eq!(preserved.steps()[0].id, original.steps()[0].id);
    assert_eq!(
        preserved.steps()[0].url_template,
        original.steps()[0].url_template
    );
    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 1);
    assert_eq!(audit.list_by_tenant(tenant).await.unwrap(), audit_before);

    let retry_entry = AuditLogEntry {
        id: AuditLogEntryId::new(),
        metadata: json!({"monitor_id": original.monitor_id.0.to_string()}),
        ..existing_entry.clone()
    };

    assert!(
        repo.delete_with_audit(&original, &retry_entry)
            .await
            .unwrap()
    );
    assert!(repo.find_by_id(original.id).await.unwrap().is_none());
    assert_eq!(repo.count_for_tenant(tenant).await.unwrap(), 0);

    let after_success = audit.list_by_tenant(tenant).await.unwrap();
    assert_eq!(after_success.len(), audit_before.len() + 1);
    assert!(after_success.contains(&existing_entry));
    assert!(after_success.contains(&retry_entry));

    let repeated_entry = AuditLogEntry {
        id: AuditLogEntryId::new(),
        ..retry_entry
    };
    assert!(
        !repo
            .delete_with_audit(&original, &repeated_entry)
            .await
            .unwrap()
    );
    assert_eq!(audit.list_by_tenant(tenant).await.unwrap(), after_success);

    println!("Failed audit preserved the flow and quota usage.");
    println!("Retry deleted the flow with one additional audit.");
    println!("Repeated deletion produced no additional audit.");
}
