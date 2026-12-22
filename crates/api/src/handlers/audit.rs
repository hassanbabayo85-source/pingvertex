use crate::{error::ApiError, state::AppState};
use axum::{
    Json,
    extract::{Extension, Query, State},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use domain::shared::types::{AuthenticatedUser, Permission};
use serde::{Deserialize, Serialize};
use shared::time::Timestamp;
use uuid::Uuid;

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 100;

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
    pub action: Option<String>,
    pub actor: Option<Uuid>,
    pub tenant: Option<Uuid>,
    pub target: Option<String>,
    #[serde(default, with = "shared::time::rfc3339::option")]
    pub from: Option<Timestamp>,
    #[serde(default, with = "shared::time::rfc3339::option")]
    pub to: Option<Timestamp>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntryResponse {
    pub id: String,
    pub actor_user_id: String,
    pub tenant_id: Option<String>,
    pub action: String,
    pub target_id: String,
    pub metadata: serde_json::Value,
    #[serde(with = "shared::time::rfc3339")]
    pub created_at: Timestamp,
    pub source: String,
}
#[derive(Debug, Serialize)]
pub struct AuditPageResponse {
    pub items: Vec<AuditEntryResponse>,
    pub next_cursor: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CursorPayload {
    #[serde(with = "shared::time::rfc3339")]
    pub(crate) created_at: Timestamp,
    pub(crate) id: Uuid,
}

pub(crate) fn decode_cursor(
    raw: Option<&str>,
) -> Result<Option<application::ports::AuditLogCursor>, ApiError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.len() > 512 {
        return Err(ApiError::bad_request("audit cursor is too long"));
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(raw)
        .map_err(|_| ApiError::bad_request("invalid audit cursor"))?;
    let payload: CursorPayload = serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::bad_request("invalid audit cursor"))?;
    Ok(Some(application::ports::AuditLogCursor {
        created_at: payload.created_at,
        id: payload.id,
    }))
}
pub(crate) fn response(entry: domain::AuditLogEntry) -> AuditEntryResponse {
    AuditEntryResponse {
        id: entry.id.0.to_string(),
        actor_user_id: entry.actor_user_id.0.to_string(),
        tenant_id: entry.tenant_id.map(|t| t.0.to_string()),
        action: format!("{:?}", entry.action),
        target_id: entry.target_id,
        metadata: entry.metadata,
        created_at: entry.created_at,
        source: "audit".to_owned(),
    }
}
pub(crate) fn decode_cursor_for_admin(
    raw: Option<&str>,
) -> Result<Option<application::ports::AuditLogCursor>, ApiError> {
    decode_cursor(raw)
}
pub(crate) fn response_for_admin(entry: domain::AuditLogEntry) -> AuditEntryResponse {
    response(entry)
}

pub async fn tenant_audit(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Query(query): Query<AuditQuery>,
) -> Result<Json<AuditPageResponse>, ApiError> {
    user.require(Permission::ViewAuditLog)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    if query.tenant.is_some() {
        return Err(ApiError::forbidden(
            "tenant is fixed by the authenticated context",
        ));
    }
    _validate_date_range(query.from, query.to)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let cursor = decode_cursor(query.cursor.as_deref())?;
    let tenant_id = user.tenant_context().tenant_id();
    let filter = application::ports::AuditLogFilter {
        actor_user_id: query.actor.map(domain::UserId),
        tenant_id: Some(tenant_id),
        action: query.action.clone(),
        target_id: query.target.clone(),
        from: query.from,
        to: query.to,
    };
    let generic = state
        .audit_log_entry_repository
        .list_page(&filter, cursor, (limit + 1) as u32)
        .await
        .map_err(|e| ApiError::internal_with_source("failed to load tenant audit", e))?;
    let mut items = Vec::with_capacity(generic.entries.len());
    for entry in generic.entries {
        items.push(response(entry));
    }
    items.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    let has_more = items.len() > limit || generic.has_more;
    items.truncate(limit);
    let next_cursor = if has_more {
        items
            .last()
            .and_then(|last| Uuid::parse_str(&last.id).ok())
            .and_then(|id| {
                items
                    .last()
                    .map(|entry| encode_cursor_payload(entry.created_at, id))
            })
    } else {
        None
    };
    Ok(Json(AuditPageResponse { items, next_cursor }))
}

pub(crate) fn encode_cursor_payload(created_at: Timestamp, id: Uuid) -> String {
    URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&CursorPayload { created_at, id }).expect("audit cursor serialization"),
    )
}

pub fn _validate_date_range(
    from: Option<Timestamp>,
    to: Option<Timestamp>,
) -> Result<(), ApiError> {
    if from.zip(to).is_some_and(|(a, b)| a >= b) {
        return Err(ApiError::bad_request("audit from must be earlier than to"));
    }
    Ok(())
}

#[cfg(test)]
mod timestamp_migration_tests {
    use super::*;

    #[test]
    fn legacy_audit_cursor_round_trips_without_encoding_changes() {
        let id = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap();

        let legacy = URL_SAFE_NO_PAD.encode(
            br#"{"created_at":"1970-01-01T00:00:00.123400Z","id":"550e8400-e29b-41d4-a716-446655440000"}"#,
        );

        let decoded = decode_cursor(Some(&legacy)).unwrap().unwrap();

        assert_eq!(decoded.id, id);
        assert_eq!(decoded.created_at.unix_timestamp_nanos(), 123_400_000);

        assert_eq!(
            encode_cursor_payload(decoded.created_at, decoded.id),
            legacy
        );
    }

    #[test]
    fn audit_query_normalizes_offset_and_accepts_missing_to() {
        let uri: axum::http::Uri = "/audit?from=1970-01-01T01%3A00%3A00%2B01%3A00"
            .parse()
            .unwrap();

        let Query(query) = Query::<AuditQuery>::try_from_uri(&uri).unwrap();

        assert_eq!(query.from, Some(Timestamp::UNIX_EPOCH));
        assert!(query.to.is_none());
    }
}
