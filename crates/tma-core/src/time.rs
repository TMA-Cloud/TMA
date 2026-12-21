//! Timestamps on the wire and on screen. The JSON form is the one chrono wrote
//! ("2026-01-05T14:30:00.120Z": 0, 3, 6 or 9 fraction digits), so clients built
//! before the move to jiff read every answer the same way.

use std::fmt::Write as _;

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::{Offset, TimeZone};
use serde::{Deserialize, Deserializer, Serializer};

/// `at` on the wall clock of this computer's (or browser's) time zone.
pub fn local(at: Timestamp) -> DateTime {
    TimeZone::system().to_datetime(at)
}

/// RFC 3339 in UTC with the shortest of 0, 3, 6 or 9 fraction digits, ending in
/// `Z` or, with `z` false, `+00:00`.
pub fn rfc3339(at: Timestamp, z: bool) -> String {
    let utc = Offset::UTC.to_datetime(at);
    let mut out = utc.strftime("%Y-%m-%dT%H:%M:%S").to_string();
    let nanos = utc.subsec_nanosecond();
    // Writing to a String can't fail.
    let _ = match nanos {
        0 => Ok(()),
        n if n % 1_000_000 == 0 => write!(out, ".{:03}", n / 1_000_000),
        n if n % 1_000 == 0 => write!(out, ".{:06}", n / 1_000),
        n => write!(out, ".{n:09}"),
    };
    out.push_str(if z { "Z" } else { "+00:00" });
    out
}

/// RFC 3339 in UTC with exactly three fraction digits (truncated), ending in `Z`.
pub fn rfc3339_millis(at: Timestamp) -> String {
    let utc = Offset::UTC.to_datetime(at);
    format!("{}.{:03}Z", utc.strftime("%Y-%m-%dT%H:%M:%S"), utc.subsec_nanosecond() / 1_000_000)
}

/// Any RFC 3339 timestamp, whatever its offset.
pub fn parse(text: &str) -> Result<Timestamp, jiff::Error> {
    text.parse()
}

/// `#[serde(with = "tma_core::time::wire")]` for a `Timestamp` field.
pub mod wire {
    use super::*;

    pub fn serialize<S: Serializer>(at: &Timestamp, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&rfc3339(*at, true))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse(&text).map_err(serde::de::Error::custom)
    }

    /// `#[serde(with = "tma_core::time::wire::option", default)]` for an `Option<Timestamp>`.
    pub mod option {
        use super::*;

        pub fn serialize<S: Serializer>(at: &Option<Timestamp>, serializer: S) -> Result<S::Ok, S::Error> {
            match at {
                Some(at) => serializer.serialize_some(&rfc3339(*at, true)),
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Timestamp>, D::Error> {
            Option::<String>::deserialize(deserializer)?
                .map(|text| parse(&text).map_err(serde::de::Error::custom))
                .transpose()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(second: i64, nanos: i32) -> Timestamp {
        Timestamp::new(second, nanos).unwrap()
    }

    /// The strings chrono 0.4 wrote for the same instants (serde, `to_rfc3339`,
    /// `to_rfc3339_opts(Millis, true)`): old clients parse exactly these.
    #[test]
    fn matches_chrono() {
        let cases = [
            (at(1_700_000_000, 0), "2023-11-14T22:13:20Z", "2023-11-14T22:13:20.000Z"),
            (at(1_700_000_000, 120_000_000), "2023-11-14T22:13:20.120Z", "2023-11-14T22:13:20.120Z"),
            (at(1_700_000_000, 123_400_000), "2023-11-14T22:13:20.123400Z", "2023-11-14T22:13:20.123Z"),
            (at(1_700_000_000, 123_456_000), "2023-11-14T22:13:20.123456Z", "2023-11-14T22:13:20.123Z"),
            (at(1_700_000_000, 123_456_789), "2023-11-14T22:13:20.123456789Z", "2023-11-14T22:13:20.123Z"),
            (at(1_700_000_000, 100), "2023-11-14T22:13:20.000000100Z", "2023-11-14T22:13:20.000Z"),
            (at(0, 0), "1970-01-01T00:00:00Z", "1970-01-01T00:00:00.000Z"),
            (at(-1, 500_000_000), "1969-12-31T23:59:59.500Z", "1969-12-31T23:59:59.500Z"),
        ];
        for (at, wire, millis) in cases {
            assert_eq!(rfc3339(at, true), wire);
            assert_eq!(rfc3339(at, false), wire.replace('Z', "+00:00"));
            assert_eq!(rfc3339_millis(at), millis);
            assert_eq!(parse(wire).unwrap(), at);
        }
    }

    #[test]
    fn parses_what_chrono_parsed() {
        let whole = at(1_700_000_000, 0);
        assert_eq!(parse("2023-11-14T22:13:20.123456+00:00").unwrap(), at(1_700_000_000, 123_456_000));
        assert_eq!(parse("2023-11-15T00:13:20+02:00").unwrap(), whole);
        assert_eq!(parse("2023-11-14 22:13:20Z").unwrap(), whole);
        assert_eq!(parse("2023-11-14t22:13:20z").unwrap(), whole);
        assert_eq!(parse("2023-11-14T22:13:20.1Z").unwrap(), at(1_700_000_000, 100_000_000));
        assert!(parse("2023-11-14T22:13:20").is_err());
    }
}
