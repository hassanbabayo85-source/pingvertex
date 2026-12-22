//! Shared date-time interoperability during the chrono-to-time migration.

// Retain the legacy exports until all consumers have migrated.
pub use chrono::{DateTime, Utc};

/// Native timestamp type supported by SQLx's `time` feature.
pub type Timestamp = ::time::OffsetDateTime;

/// Current UTC timestamp.
#[must_use]
pub fn utc_now() -> Timestamp {
    Timestamp::now_utc()
}

/// RFC3339 serialization compatible with conventional Chrono UTC JSON.
///
/// UTC normalization ensures a `Z` suffix rather than retaining the
/// original offset. Fractional seconds retain Chrono's 0/3/6/9 digit
/// precision convention.
///
/// Leap seconds cannot be represented faithfully by OffsetDateTime.
/// Reject them explicitly rather than silently changing the instant.
pub mod rfc3339 {
    use super::Timestamp;
    use ::time::format_description::well_known::Rfc3339;
    use serde::{Deserialize, Deserializer, Serializer};

    fn parse_utc(value: &str) -> Result<Timestamp, String> {
        if value.as_bytes().get(17..19) == Some(b"60") {
            return Err("leap-second timestamps are not supported".to_string());
        }

        let parsed = Timestamp::parse(value, &Rfc3339).map_err(|error| error.to_string())?;

        Timestamp::from_unix_timestamp_nanos(parsed.unix_timestamp_nanos())
            .map_err(|error| error.to_string())
    }

    fn format_utc(value: &Timestamp) -> Result<String, String> {
        let utc = Timestamp::from_unix_timestamp_nanos(value.unix_timestamp_nanos())
            .map_err(|error| error.to_string())?;

        let formatted = utc.format(&Rfc3339).map_err(|error| error.to_string())?;

        let nanos = utc.nanosecond();

        if nanos == 0 {
            return Ok(formatted);
        }

        let digits = if nanos.is_multiple_of(1_000_000) {
            3
        } else if nanos.is_multiple_of(1_000) {
            6
        } else {
            9
        };

        let fraction = format!("{nanos:09}");

        let (prefix, _) = formatted
            .split_once('.')
            .ok_or_else(|| "RFC3339 formatter omitted fractional seconds".to_string())?;

        Ok(format!("{prefix}.{}Z", &fraction[..digits]))
    }

    pub fn serialize<S>(value: &Timestamp, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let formatted = format_utc(value).map_err(serde::ser::Error::custom)?;

        serializer.serialize_str(&formatted)
    }

    /// Preserve the numeric UTC offset used by legacy HTTP responses.
    pub fn serialize_numeric_offset<S>(value: &Timestamp, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let formatted = format_utc(value).map_err(serde::ser::Error::custom)?;

        let prefix = formatted
            .strip_suffix('Z')
            .ok_or_else(|| serde::ser::Error::custom("expected canonical UTC timestamp"))?;

        serializer.serialize_str(&format!("{prefix}+00:00"))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Timestamp, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;

        parse_utc(&value).map_err(serde::de::Error::custom)
    }

    /// Optional RFC3339 timestamps.
    ///
    /// Apply `serde(default)` to fields that may be absent in JSON.
    pub mod option {
        use super::{Timestamp, format_utc, parse_utc};
        use serde::{Deserialize, Deserializer, Serializer};

        pub fn serialize<S>(value: &Option<Timestamp>, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: Serializer,
        {
            match value {
                Some(timestamp) => {
                    let formatted = format_utc(timestamp).map_err(serde::ser::Error::custom)?;

                    serializer.serialize_some(&formatted)
                }
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<Timestamp>, D::Error>
        where
            D: Deserializer<'de>,
        {
            let value = Option::<String>::deserialize(deserializer)?;

            value
                .as_deref()
                .map(parse_utc)
                .transpose()
                .map_err(serde::de::Error::custom)
        }
    }
}
