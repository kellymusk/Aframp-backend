//! Keyset (cursor) pagination shared by the list endpoints.
//!
//! # Stability guarantee
//!
//! A cursor names the last row returned, not an offset. List queries order by
//! `(created_at, id) DESC` and resume with `(created_at, id) < cursor`, so
//! inserting rows while a client is paging never duplicates or skips a row
//! that existed when page 1 was fetched. New rows normally sort ahead of the
//! cursor, so they don't appear in the current scan; clients see them by
//! starting again without a cursor.
//!
//! This holds only while:
//! - the query orders by, and compares, both columns (`created_at` alone would
//!   skip rows that share a timestamp across a page boundary);
//! - `created_at` and `id` are never updated;
//! - rows keep matching the query's filters. Pages are not a snapshot: a row
//!   whose `status` changes mid-scan can enter or leave a filtered list.
//!
//! `tests/pagination_flow.rs` checks this for transactions, payment requests
//! and withdrawals. See `docs/proposals/1442-pagination-helper.md` for the
//! proposed shared cursor-parsing helper; it does not change this guarantee.

use chrono::{DateTime, Utc};
use uuid::Uuid;

/// Opaque cursor for keyset pagination, encoding the `(created_at, id)` of
/// the last row seen. Using both columns (rather than `created_at` alone)
/// keeps the cursor stable when multiple rows share the same timestamp.
///
/// On the wire it's unpadded base64url of `"<rfc3339>_<uuid>"`, so clients
/// treat it as an opaque token rather than something to construct.
#[derive(Debug, Clone, Copy)]
pub struct Cursor {
    pub created_at: DateTime<Utc>,
    pub id: Uuid,
}

impl Cursor {
    pub fn encode(&self) -> String {
        base64url_encode(format!("{}_{}", self.created_at.to_rfc3339(), self.id).as_bytes())
    }

    pub fn decode(raw: &str) -> Option<Cursor> {
        let plain = String::from_utf8(base64url_decode(raw)?).ok()?;
        let (ts, id) = plain.rsplit_once('_')?;
        let created_at = DateTime::parse_from_rfc3339(ts).ok()?.with_timezone(&Utc);
        let id = Uuid::parse_str(id).ok()?;
        Some(Cursor { created_at, id })
    }
}

/// Wraps a page of results with cursor and pagination metadata.
/// `total_count` is optional because some list queries deliberately avoid a
/// second COUNT(*) scan; endpoints that can provide it should use
/// [`Page::with_total_count`].
#[derive(serde::Serialize)]
pub struct Page<T> {
    pub data: Vec<T>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub total_count: Option<i64>,
}

impl<T> Page<T> {
    pub fn new(mut data: Vec<T>, limit: i64, cursor_of: impl Fn(&T) -> Cursor) -> Page<T> {
        let next_cursor = if data.len() as i64 > limit {
            data.pop();
            data.last().map(|last| cursor_of(last).encode())
        } else {
            None
        };
        Page {
            data,
            has_more: next_cursor.is_some(),
            next_cursor,
            total_count: None,
        }
    }

    /// Attach a count computed with the same filters as the data query.
    pub fn with_total_count(mut self, total_count: i64) -> Page<T> {
        self.total_count = Some(total_count);
        self
    }
}

const BASE64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Unpadded base64url (RFC 4648 §5). Small enough to keep here rather than
/// add a dependency just for cursors.
fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(BASE64URL[((n >> (18 - 6 * i)) & 0x3f) as usize] as char);
        }
    }
    out
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let values = input
        .bytes()
        .map(|c| BASE64URL.iter().position(|&b| b == c).map(|v| v as u32))
        .collect::<Option<Vec<u32>>>()?;
    if values.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(values.len() * 3 / 4);
    for chunk in values.chunks(4) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, v)| acc | (v << (18 - 6 * i)));
        for i in 0..chunk.len() - 1 {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        // #1305: decoding attacker-controlled cursors must never panic.
        #[test]
        fn decode_never_panics_on_arbitrary_input(raw in ".{0,200}") {
            let _ = Cursor::decode(&raw);
        }

        #[test]
        fn decode_never_panics_on_base64url_shaped_input(raw in "[A-Za-z0-9_-]{0,120}") {
            let _ = Cursor::decode(&raw);
        }

        #[test]
        fn encode_then_decode_round_trips(secs in 0i64..4_102_444_800, nanos in 0u32..1_000_000_000, id in any::<u128>()) {
            let cursor = Cursor {
                created_at: chrono::DateTime::from_timestamp(secs, nanos).unwrap(),
                id: uuid::Uuid::from_u128(id),
            };
            let decoded = Cursor::decode(&cursor.encode()).expect("own cursors decode");
            prop_assert_eq!(decoded.created_at, cursor.created_at);
            prop_assert_eq!(decoded.id, cursor.id);
        }
    }

    #[test]
    fn cursor_round_trips_and_is_opaque() {
        let cursor = Cursor {
            created_at: DateTime::parse_from_rfc3339("2026-09-26T12:34:56.789Z")
                .unwrap()
                .with_timezone(&Utc),
            id: Uuid::parse_str("5f0c7c1e-2d4b-4a8e-9a55-0c1f1b2a3d4e").unwrap(),
        };
        let encoded = cursor.encode();
        assert!(encoded
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert!(
            !encoded.contains("2026"),
            "cursor must not expose the raw timestamp"
        );

        let decoded = Cursor::decode(&encoded).expect("round trip");
        assert_eq!(decoded.created_at, cursor.created_at);
        assert_eq!(decoded.id, cursor.id);
    }

    #[test]
    fn cursor_round_trips_edge_case_timestamps() {
        for ts in [
            "2024-01-15T10:30:00+00:00",
            "2024-01-15T10:30:00.123456789-05:30",
            "2024-06-30T23:59:59.000000001+14:00",
            "2024-12-31T23:59:59Z",
        ] {
            let created_at = DateTime::parse_from_rfc3339(ts)
                .unwrap()
                .with_timezone(&Utc);
            let cursor = Cursor {
                created_at,
                id: Uuid::new_v4(),
            };
            let decoded = Cursor::decode(&cursor.encode()).expect("round trip");
            assert_eq!(decoded.created_at, cursor.created_at);
            assert_eq!(decoded.id, cursor.id);
        }
    }

    #[test]
    fn base64url_matches_rfc4648_vectors() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg"),
            ("fo", "Zm8"),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg"),
            ("fooba", "Zm9vYmE"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64url_encode(plain.as_bytes()), encoded);
            assert_eq!(base64url_decode(encoded).unwrap(), plain.as_bytes());
        }
        assert_eq!(base64url_encode(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn rejects_malformed_cursors() {
        assert!(Cursor::decode("not base64!").is_none());
        assert!(Cursor::decode("A").is_none());
        assert!(Cursor::decode(&base64url_encode(b"no-separator")).is_none());
        assert!(Cursor::decode(&base64url_encode(b"yesterday_not-a-uuid")).is_none());
    }
}
