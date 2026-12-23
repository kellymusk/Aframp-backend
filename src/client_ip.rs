//! Resolving the client's address for rate limiting and audit logs.

use std::net::{IpAddr, SocketAddr};

use axum::extract::ConnectInfo;
use axum::http::{Extensions, HeaderMap};

/// The client's IP. By default this is the socket peer: anything in a
/// request header could have been typed by the client. Behind reverse
/// proxies (`TRUST_PROXY_HEADERS=true`) the peer is the nearest proxy, so the
/// address comes from `X-Forwarded-For` instead.
///
/// Each of our `trusted_proxy_count` proxies appends the address it received
/// the request from, so the *rightmost* `trusted_proxy_count` entries were
/// written by us and the entry just left of them is the first one a client
/// could have forged. The client is the leftmost of those trusted entries:
/// entry `len - trusted_proxy_count`. Anything further left is whatever the
/// client sent and is never used, so a spoofed prefix cannot change the result.
///
/// Falls back to the socket peer when the header is shorter than the
/// configured chain (the request did not come through every trusted proxy)
/// or the selected entry is not an IP address.
pub fn client_ip(
    headers: &HeaderMap,
    extensions: &Extensions,
    trust_proxy_headers: bool,
    trusted_proxy_count: usize,
) -> Option<IpAddr> {
    let peer = extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip());
    if !trust_proxy_headers || trusted_proxy_count == 0 {
        return peer;
    }
    rightmost_forwarded(
        headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|value| value.to_str().ok()),
    )
    .or(peer)
}

/// The rightmost parseable address across the `X-Forwarded-For` header
/// values, which is the rate-limit key's only attacker-influenced input.
/// Split out so it can be fuzzed without building a `HeaderMap`.
pub fn rightmost_forwarded<'a>(values: impl IntoIterator<Item = &'a str>) -> Option<IpAddr> {
    values
        .into_iter()
        .flat_map(|value| value.split(','))
        .filter_map(|entry| entry.trim().parse::<IpAddr>().ok())
        .last()
    let entries: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .collect();
    entries
        .len()
        .checked_sub(trusted_proxy_count)
        .and_then(|index| entries[index].parse::<IpAddr>().ok())
        .or(peer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_peer(ip: &str) -> Extensions {
        let mut extensions = Extensions::new();
        extensions.insert(ConnectInfo(SocketAddr::new(ip.parse().unwrap(), 4000)));
        extensions
    }

    fn forwarded(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", value.parse().unwrap());
        headers
    }

    #[test]
    fn untrusted_headers_are_ignored() {
        let ip = client_ip(&forwarded("203.0.113.9"), &with_peer("10.0.0.2"), false, 1);
        assert_eq!(ip, Some("10.0.0.2".parse().unwrap()));
    }

    #[test]
    fn single_hop_uses_the_rightmost_entry_not_the_client_supplied_one() {
        // The client sent "1.2.3.4"; our proxy appended the real peer.
        let ip = client_ip(
            &forwarded("1.2.3.4, 198.51.100.7"),
            &with_peer("10.0.0.2"),
            true,
            1,
        );
        assert_eq!(ip, Some("198.51.100.7".parse().unwrap()));
    }

    #[test]
    fn multi_hop_returns_the_leftmost_of_the_trusted_entries() {
        // client -> edge proxy -> inner proxy -> app. The edge appended the
        // client's address, the inner proxy appended the edge's.
        let ip = client_ip(
            &forwarded("198.51.100.7, 10.1.1.1"),
            &with_peer("10.1.1.2"),
            true,
            2,
        );
        assert_eq!(ip, Some("198.51.100.7".parse().unwrap()));
    }

    #[test]
    fn spoofed_prefix_does_not_change_the_result() {
        // The client prepends forged addresses; with two trusted hops only
        // the last two entries are ours.
        let ip = client_ip(
            &forwarded("6.6.6.6, 7.7.7.7, 198.51.100.7, 10.1.1.1"),
            &with_peer("10.1.1.2"),
            true,
            2,
        );
        assert_eq!(ip, Some("198.51.100.7".parse().unwrap()));

        // One trusted hop must not accept the forged leftmost value either.
        let ip = client_ip(
            &forwarded("6.6.6.6, 198.51.100.7"),
            &with_peer("10.0.0.2"),
            true,
            1,
        );
        assert_eq!(ip, Some("198.51.100.7".parse().unwrap()));
    }

    #[test]
    fn entries_split_across_several_header_lines_are_counted_in_order() {
        let mut headers = HeaderMap::new();
        headers.append("x-forwarded-for", "6.6.6.6, 198.51.100.7".parse().unwrap());
        headers.append("x-forwarded-for", "10.1.1.1".parse().unwrap());
        let ip = client_ip(&headers, &with_peer("10.1.1.2"), true, 2);
        assert_eq!(ip, Some("198.51.100.7".parse().unwrap()));
    }

    #[test]
    fn a_header_shorter_than_the_trusted_chain_falls_back_to_the_peer() {
        // Two proxies are expected but only one entry arrived: the request
        // skipped a hop, so the lone entry could be client-supplied.
        let ip = client_ip(&forwarded("1.2.3.4"), &with_peer("10.1.1.2"), true, 2);
        assert_eq!(ip, Some("10.1.1.2".parse().unwrap()));
    }

    #[test]
    fn zero_trusted_proxies_never_reads_the_header() {
        let ip = client_ip(&forwarded("1.2.3.4"), &with_peer("10.0.0.2"), true, 0);
        assert_eq!(ip, Some("10.0.0.2".parse().unwrap()));
    }

    #[test]
    fn trusted_proxy_without_a_usable_header_falls_back_to_the_peer() {
        let ip = client_ip(&forwarded("not-an-ip"), &with_peer("10.0.0.2"), true, 1);
        assert_eq!(ip, Some("10.0.0.2".parse().unwrap()));
        assert_eq!(
            client_ip(&HeaderMap::new(), &Extensions::new(), true, 1),
            None
        );
    }
}
