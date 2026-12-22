//! PostgreSQL compatibility contract for chrono-to-time migration.
//!
//! The test uses a temporary table inside a transaction and checks
//! the database identity before executing any DDL.

use chrono::{DateTime, Utc};
use sqlx::postgres::PgPoolOptions;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

fn chrono_nanoseconds(timestamp: DateTime<Utc>) -> i128 {
    i128::from(timestamp.timestamp()) * 1_000_000_000
        + i128::from(timestamp.timestamp_subsec_nanos())
}

#[tokio::test]
#[ignore = "requires a dedicated PostgreSQL quota test database"]
async fn postgres_chrono_and_time_timestamptz_round_trip() {
    let url = std::env::var("PV_QUOTA_TEST_DATABASE_URL")
        .expect("dedicated PostgreSQL test URL is required");

    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("dedicated PostgreSQL connection failed");

    let identity: (String, String) =
        sqlx::query_as("SELECT current_database()::text, current_user::text")
            .fetch_one(&pool)
            .await
            .unwrap();

    assert_eq!(
        identity,
        (
            "pingvertex_quota_test".to_string(),
            "pingvertex_test".to_string(),
        ),
        "refusing to run outside the dedicated test database"
    );

    let mut tx = pool.begin().await.unwrap();

    sqlx::query(
        "CREATE TEMP TABLE pv_timestamp_compatibility (
            id INTEGER PRIMARY KEY,
            legacy_timestamp TIMESTAMPTZ NOT NULL,
            modern_timestamp TIMESTAMPTZ NOT NULL,
            optional_timestamp TIMESTAMPTZ
        ) ON COMMIT DROP",
    )
    .execute(&mut *tx)
    .await
    .unwrap();

    // PostgreSQL TIMESTAMPTZ has microsecond precision.
    // Include values on both sides of the Unix and PostgreSQL epochs.

    let cases = [
        "1969-12-31T23:59:59.999999Z",
        "1970-01-01T00:00:00Z",
        "1999-12-31T23:59:59.999999Z",
        "2000-01-01T00:00:00Z",
        "2000-02-29T12:34:56.123456Z",
        "2026-12-22T08:15:30.123456Z",
        "2026-12-22T09:15:30.123456+01:00",
        "2026-12-22T03:15:30.123456-05:00",
    ];

    for (index, timestamp) in cases.iter().enumerate() {
        let legacy = DateTime::parse_from_rfc3339(timestamp)
            .unwrap()
            .with_timezone(&Utc);

        let replacement = OffsetDateTime::parse(timestamp, &Rfc3339).unwrap();

        let expected = chrono_nanoseconds(legacy);

        assert_eq!(replacement.unix_timestamp_nanos(), expected);

        sqlx::query(
            "INSERT INTO pv_timestamp_compatibility (
                id,
                legacy_timestamp,
                modern_timestamp,
                optional_timestamp
            ) VALUES ($1, $2, $3, $4)",
        )
        .bind(index as i32)
        .bind(legacy)
        .bind(replacement)
        .bind(Some(replacement))
        .execute(&mut *tx)
        .await
        .unwrap();
    }

    // Read the same stored instants under a different session timezone.

    sqlx::query("SET LOCAL TIME ZONE 'Africa/Lagos'")
        .execute(&mut *tx)
        .await
        .unwrap();

    for (index, timestamp) in cases.iter().enumerate() {
        let expected = chrono_nanoseconds(
            DateTime::parse_from_rfc3339(timestamp)
                .unwrap()
                .with_timezone(&Utc),
        );

        let (read_using_time, read_using_chrono, optional_time, optional_chrono): (
            OffsetDateTime,
            DateTime<Utc>,
            Option<OffsetDateTime>,
            Option<DateTime<Utc>>,
        ) = sqlx::query_as(
            "SELECT
                legacy_timestamp,
                modern_timestamp,
                optional_timestamp,
                optional_timestamp
             FROM pv_timestamp_compatibility
             WHERE id = $1",
        )
        .bind(index as i32)
        .fetch_one(&mut *tx)
        .await
        .unwrap();

        assert_eq!(
            read_using_time.unix_timestamp_nanos(),
            expected,
            "Chrono write -> time read: {timestamp}"
        );

        assert_eq!(
            chrono_nanoseconds(read_using_chrono),
            expected,
            "time write -> Chrono read: {timestamp}"
        );

        assert_eq!(optional_time.unwrap().unix_timestamp_nanos(), expected);

        assert_eq!(chrono_nanoseconds(optional_chrono.unwrap()), expected);

        println!("Verified timestamp: {timestamp}");
    }

    sqlx::query(
        "UPDATE pv_timestamp_compatibility
         SET optional_timestamp = $1
         WHERE id = $2",
    )
    .bind(Option::<OffsetDateTime>::None)
    .bind(0_i32)
    .execute(&mut *tx)
    .await
    .unwrap();

    let (modern_null, legacy_null): (Option<OffsetDateTime>, Option<DateTime<Utc>>) =
        sqlx::query_as(
            "SELECT optional_timestamp, optional_timestamp
         FROM pv_timestamp_compatibility
         WHERE id = $1",
        )
        .bind(0_i32)
        .fetch_one(&mut *tx)
        .await
        .unwrap();

    assert!(modern_null.is_none());
    assert!(legacy_null.is_none());

    tx.rollback().await.unwrap();

    println!("All eight timestamp round trips verified.");
    println!("Optional NULL values verified.");
    println!("Temporary test transaction rolled back.");
}
