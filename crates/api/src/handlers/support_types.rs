use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct CreateSupportTicketRequest {
    pub subject: String,
    pub category: String,
}

#[derive(Debug, Deserialize)]
pub struct ReplyToSupportTicketRequest {
    pub message: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateSupportTicketStatusRequest {
    pub status: String,
}

#[derive(Debug, Serialize)]
pub struct SupportTicketResponse {
    pub id: String,
    pub ticket_number: String,
    pub subject: String,
    pub category: String,
    pub status: String,
    #[serde(serialize_with = "shared::time::rfc3339::serialize_numeric_offset")]
    pub created_at: shared::time::Timestamp,
    #[serde(serialize_with = "shared::time::rfc3339::serialize_numeric_offset")]
    pub updated_at: shared::time::Timestamp,
}

impl From<domain::entities::SupportTicket> for SupportTicketResponse {
    fn from(t: domain::entities::SupportTicket) -> Self {
        Self {
            id: t.id.0.to_string(),
            ticket_number: t.ticket_number,
            subject: t.subject,
            category: t.category.as_str().to_string(),
            status: t.status.as_str().to_string(),
            created_at: t.created_at,
            updated_at: t.updated_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SupportMessageResponse {
    pub id: String,
    pub ticket_id: String,
    pub author_id: String,
    pub message: String,
    #[serde(serialize_with = "shared::time::rfc3339::serialize_numeric_offset")]
    pub created_at: shared::time::Timestamp,
}

impl From<domain::entities::SupportMessage> for SupportMessageResponse {
    fn from(m: domain::entities::SupportMessage) -> Self {
        Self {
            id: m.id.0.to_string(),
            ticket_id: m.ticket_id.0.to_string(),
            author_id: m.author_id.0.to_string(),
            message: m.message,
            created_at: m.created_at,
        }
    }
}

#[cfg(test)]
mod timestamp_tests {
    use super::*;
    use domain::entities::{
        CreateSupportMessage, CreateSupportTicket, SupportMessage, SupportTicket,
    };
    use domain::enums::{SupportCategory, SupportTicketStatus};
    use domain::shared::ids::{SupportMessageId, SupportTicketId, TenantId, UserId};
    use shared::time::Timestamp;

    #[test]
    fn support_responses_preserve_legacy_numeric_utc_offsets() {
        let mut ticket = SupportTicket::create(CreateSupportTicket {
            id: SupportTicketId::new(),
            ticket_number: "PV-TEST1234".into(),
            tenant_id: TenantId::new(),
            created_by: UserId::new(),
            subject: "Monitor assistance".into(),
            category: SupportCategory::Monitor,
            status: SupportTicketStatus::Open,
        })
        .unwrap();

        let mut message = SupportMessage::create(CreateSupportMessage {
            id: SupportMessageId::new(),
            ticket_id: ticket.id,
            author_id: ticket.created_by,
            message: "Please check this monitor".into(),
        })
        .unwrap();

        ticket.created_at = Timestamp::from_unix_timestamp_nanos(100_000_000).unwrap();

        ticket.updated_at = Timestamp::from_unix_timestamp_nanos(1_123_400_000).unwrap();

        message.created_at = ticket.updated_at;

        let ticket_json = serde_json::to_value(SupportTicketResponse::from(ticket)).unwrap();

        let message_json = serde_json::to_value(SupportMessageResponse::from(message)).unwrap();

        assert_eq!(ticket_json["created_at"], "1970-01-01T00:00:00.100+00:00");
        assert_eq!(
            ticket_json["updated_at"],
            "1970-01-01T00:00:01.123400+00:00"
        );
        assert_eq!(
            message_json["created_at"],
            "1970-01-01T00:00:01.123400+00:00"
        );
    }
}
