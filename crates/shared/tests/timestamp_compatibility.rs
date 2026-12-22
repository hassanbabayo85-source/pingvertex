//! Compatibility contracts for the gradual chrono-to-time migration.
//!
//! These tests compare existing JSON and timestamp behavior without
//! changing any production date-time types.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, UtcOffset};

#[derive(Debug, Serialize, Deserialize)]
struct LegacyTimestamp {
    created_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ReplacementTimestamp {
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
}

fn legacy_nanoseconds(timestamp: DateTime<Utc>) -> i128 {
    i128::from(timestamp.timestamp()) * 1_000_000_000
        + i128::from(timestamp.timestamp_subsec_nanos())
}

#[test]
fn replacement_reads_existing_rfc3339_timestamps() {
    let cases = [
        "1970-01-01T00:00:00Z",
        "1969-12-31T23:59:59.500Z",
        "2000-02-29T12:34:56Z",
        "2026-12-22T08:15:30.123Z",
        "2026-12-22T08:15:30.123456Z",
        "2026-12-22T08:15:30.123456789Z",
        "2026-12-22T09:15:30.123456+01:00",
        "2026-12-22T03:15:30-05:00",
    ];

    for timestamp in cases {
        let document = serde_json::json!({
            "created_at": timestamp,
            "expires_at": timestamp,
        });

        let legacy: LegacyTimestamp = serde_json::from_value(document.clone()).unwrap();

        let replacement: ReplacementTimestamp = serde_json::from_value(document).unwrap();

        assert_eq!(
            replacement.created_at.unix_timestamp_nanos(),
            legacy_nanoseconds(legacy.created_at),
            "created_at: {timestamp}"
        );

        assert_eq!(
            replacement.expires_at.unwrap().unix_timestamp_nanos(),
            legacy_nanoseconds(legacy.expires_at.unwrap()),
            "expires_at: {timestamp}"
        );
    }
}

#[test]
fn legacy_reads_replacement_timestamp_json() {
    let created_at = OffsetDateTime::from_unix_timestamp_nanos(1_800_000_000_123_456_789)
        .unwrap()
        .to_offset(UtcOffset::UTC);

    let replacement = ReplacementTimestamp {
        created_at,
        expires_at: Some(created_at + time::Duration::minutes(15)),
    };

    let json = serde_json::to_value(&replacement).unwrap();

    assert!(json["created_at"].is_string());
    assert!(json["expires_at"].is_string());

    let legacy: LegacyTimestamp = serde_json::from_value(json).unwrap();

    assert_eq!(
        legacy_nanoseconds(legacy.created_at),
        replacement.created_at.unix_timestamp_nanos()
    );

    assert_eq!(
        legacy_nanoseconds(legacy.expires_at.unwrap()),
        replacement.expires_at.unwrap().unix_timestamp_nanos()
    );
}

#[test]
fn optional_timestamps_preserve_null_and_missing_values() {
    let cases = [
        serde_json::json!({
            "created_at": "2026-12-22T08:15:30Z",
            "expires_at": null,
        }),
        serde_json::json!({
            "created_at": "2026-12-22T08:15:30Z",
        }),
    ];

    for document in cases {
        let legacy: LegacyTimestamp = serde_json::from_value(document.clone()).unwrap();

        let replacement: ReplacementTimestamp = serde_json::from_value(document).unwrap();

        assert!(legacy.expires_at.is_none());
        assert!(replacement.expires_at.is_none());

        let json = serde_json::to_value(replacement).unwrap();

        assert!(json["expires_at"].is_null());
    }
}

#[test]
fn standard_invalid_timestamp_strings_are_rejected() {
    let invalid = [
        "not-a-timestamp",
        "2026-02-30T12:00:00Z",
        "2026-12-22T25:00:00Z",
    ];

    for timestamp in invalid {
        let document = serde_json::json!({
            "created_at": timestamp,
        });

        assert!(serde_json::from_value::<LegacyTimestamp>(document.clone(),).is_err());

        assert!(serde_json::from_value::<ReplacementTimestamp>(document,).is_err());
    }
}

#[test]
fn utc_duration_arithmetic_preserves_instants() {
    let legacy = DateTime::parse_from_rfc3339("2026-12-22T23:59:59.123456Z")
        .unwrap()
        .with_timezone(&Utc);

    let replacement =
        OffsetDateTime::from_unix_timestamp_nanos(legacy_nanoseconds(legacy)).unwrap();

    assert_eq!(
        legacy_nanoseconds(legacy + chrono::Duration::minutes(15)),
        (replacement + time::Duration::minutes(15)).unix_timestamp_nanos()
    );

    assert_eq!(
        legacy_nanoseconds(legacy - chrono::Duration::days(7)),
        (replacement - time::Duration::days(7)).unix_timestamp_nanos()
    );
}

#[derive(Debug, Serialize, Deserialize)]
struct CanonicalTimestamp {
    #[serde(with = "shared::time::rfc3339")]
    created_at: shared::time::Timestamp,
    #[serde(default, with = "shared::time::rfc3339::option")]
    expires_at: Option<shared::time::Timestamp>,
}

#[test]
fn canonical_timestamp_preserves_legacy_json_bytes() {
    let cases = [
        "0001-01-01T00:00:00Z",
        "1969-12-31T23:59:59.500Z",
        "1970-01-01T00:00:00Z",
        "2000-02-29T12:34:56Z",
        "2026-12-22T08:15:30.100Z",
        "2026-12-22T08:15:30.123400Z",
        "2026-12-22T08:15:30.123456700Z",
        "2026-12-22T08:15:30.000000001Z",
        "2026-12-22T09:15:30.123456+01:00",
        "2026-12-22T03:15:30.123456-05:00",
        "9999-12-31T23:59:59.999999999Z",
    ];

    for timestamp in cases {
        let input = serde_json::json!({
            "created_at": timestamp,
            "expires_at": timestamp,
        });

        let legacy: LegacyTimestamp = serde_json::from_value(input.clone()).unwrap();

        let canonical: CanonicalTimestamp = serde_json::from_value(input).unwrap();

        let legacy_json = serde_json::to_string(&legacy).unwrap();

        let canonical_json = serde_json::to_string(&canonical).unwrap();

        assert_eq!(legacy_json, canonical_json, "JSON changed for {timestamp}");

        assert_eq!(canonical.created_at.offset(), UtcOffset::UTC);
    }
}

#[test]
fn canonical_optional_timestamp_preserves_missing_and_null() {
    let cases = [
        serde_json::json!({
            "created_at": "2026-12-22T08:15:30Z",
        }),
        serde_json::json!({
            "created_at": "2026-12-22T08:15:30Z",
            "expires_at": null,
        }),
    ];

    for input in cases {
        let legacy: LegacyTimestamp = serde_json::from_value(input.clone()).unwrap();

        let canonical: CanonicalTimestamp = serde_json::from_value(input).unwrap();

        assert!(canonical.expires_at.is_none());

        assert_eq!(
            serde_json::to_string(&legacy).unwrap(),
            serde_json::to_string(&canonical).unwrap()
        );
    }
}

#[test]
fn canonical_timestamp_rejects_unrepresentable_leap_seconds() {
    let input = serde_json::json!({
        "created_at": "2016-12-31T23:59:60Z",
        "expires_at": null,
    });

    let error = serde_json::from_value::<CanonicalTimestamp>(input)
        .expect_err("leap seconds must not be silently normalized");

    assert!(error.to_string().contains("leap-second timestamps"));
}

#[test]
fn shared_clock_returns_utc() {
    let now = shared::time::utc_now();

    assert_eq!(now.offset(), UtcOffset::UTC);
}
