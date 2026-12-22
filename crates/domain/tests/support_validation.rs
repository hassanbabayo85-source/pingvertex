use domain::entities::{CreateSupportMessage, CreateSupportTicket, SupportMessage, SupportTicket};
use domain::enums::{SupportCategory, SupportTicketStatus};
use domain::shared::ids::{SupportMessageId, SupportTicketId, TenantId, UserId};

#[test]
fn support_ticket_accepts_valid_input() {
    let ticket = SupportTicket::create(CreateSupportTicket {
        id: SupportTicketId::new(),
        ticket_number: "PV-ABCD1234".into(),
        tenant_id: TenantId::new(),
        created_by: UserId::new(),
        subject: "Help".into(),
        category: SupportCategory::Account,
        status: SupportTicketStatus::Open,
    })
    .unwrap();
    assert_eq!(ticket.status, SupportTicketStatus::Open);
}

#[test]
fn support_ticket_rejects_empty_subject() {
    let result = SupportTicket::create(CreateSupportTicket {
        id: SupportTicketId::new(),
        ticket_number: "PV-ABCD1234".into(),
        tenant_id: TenantId::new(),
        created_by: UserId::new(),
        subject: "".into(),
        category: SupportCategory::Other,
        status: SupportTicketStatus::Open,
    });
    assert!(matches!(
        result,
        Err(domain::errors::DomainError::EmptySupportSubject)
    ));
}

#[test]
fn support_ticket_status_transition_is_validated() {
    let mut ticket = SupportTicket::create(CreateSupportTicket {
        id: SupportTicketId::new(),
        ticket_number: "PV-ABCD1234".into(),
        tenant_id: TenantId::new(),
        created_by: UserId::new(),
        subject: "Help".into(),
        category: SupportCategory::Account,
        status: SupportTicketStatus::Open,
    })
    .unwrap();

    assert!(
        ticket
            .update_status(SupportTicketStatus::InProgress)
            .is_ok()
    );
    assert!(ticket.update_status(SupportTicketStatus::Open).is_err());
}

#[test]
fn support_message_accepts_valid_input() {
    let msg = SupportMessage::create(CreateSupportMessage {
        id: SupportMessageId::new(),
        ticket_id: SupportTicketId::new(),
        author_id: UserId::new(),
        message: "Hello".into(),
    })
    .unwrap();
    assert_eq!(msg.message, "Hello");
}

#[test]
fn support_domain_timestamps_preserve_legacy_json() {
    use shared::time::Timestamp;

    let mut ticket = SupportTicket::create(CreateSupportTicket {
        id: SupportTicketId::new(),
        ticket_number: "PV-TEST1234".into(),
        tenant_id: TenantId::new(),
        created_by: UserId::new(),
        subject: "Help".into(),
        category: SupportCategory::Monitor,
        status: SupportTicketStatus::Open,
    })
    .unwrap();

    let mut message = SupportMessage::create(CreateSupportMessage {
        id: SupportMessageId::new(),
        ticket_id: ticket.id,
        author_id: ticket.created_by,
        message: "Hello".into(),
    })
    .unwrap();

    let created = Timestamp::from_unix_timestamp_nanos(100_000_000).unwrap();

    let modified = Timestamp::from_unix_timestamp_nanos(1_123_400_000).unwrap();

    ticket.created_at = created;
    ticket.updated_at = modified;
    message.created_at = modified;

    let ticket_json = serde_json::to_value(&ticket).unwrap();
    let message_json = serde_json::to_value(&message).unwrap();

    assert_eq!(ticket_json["created_at"], "1970-01-01T00:00:00.100Z");
    assert_eq!(ticket_json["updated_at"], "1970-01-01T00:00:01.123400Z");
    assert_eq!(message_json["created_at"], "1970-01-01T00:00:01.123400Z");

    let decoded_ticket: SupportTicket = serde_json::from_value(ticket_json).unwrap();

    let decoded_message: SupportMessage = serde_json::from_value(message_json).unwrap();

    assert_eq!(decoded_ticket.created_at, created);
    assert_eq!(decoded_ticket.updated_at, modified);
    assert_eq!(decoded_message.created_at, modified);
}
