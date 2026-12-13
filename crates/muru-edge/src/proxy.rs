//! Trusted proxies and forwarding headers (design specification section
//! 4.7). Nothing is trusted by default: a forwarding header from an
//! untrusted peer is removed before it can reach an application. From a
//! trusted peer, only the configured header types are applied, every
//! equivalent is removed, and the resolved client, scheme, host, port and
//! prefix travel to the worker as typed fields, with the original peer
//! beside them.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use http::HeaderMap;
use muru_proto::edge::v1 as pb;

/// Every forwarding header the edge knows, removed from untrusted peers.
const FORWARDING_HEADERS: [&str; 9] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "x-forwarded-port",
    "x-forwarded-prefix",
    "x-real-ip",
    "cf-connecting-ip",
    "true-client-ip",
];

/// The header types that carry the client's address alone, as one
/// address a content delivery network sets itself: X-Real-IP,
/// CF-Connecting-IP (Cloudflare) and True-Client-IP (Akamai, and
/// Cloudflare on request).
const CLIENT_ADDRESS_HEADERS: [&str; 3] = ["x-real-ip", "cf-connecting-ip", "true-client-ip"];

/// Who is at the other end of a connection (section 4.7, ADR 0142): a
/// TCP peer, known by its address, or the peer of a Unix socket
/// listener, which has none. The two are kinds of their own, so that
/// `loopback` in a list of peers never means a Unix socket's and `unix`
/// never a TCP peer's. A request's client is one too (issue 1337): the
/// address a trusted proxy's headers gave, as a TCP peer, or else the
/// connection's own peer, so the address lists of client classes and of
/// a maintenance window's exemptions, and a rate limit's key, tell a
/// Unix socket's peer from a loopback client as `trusted` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Peer {
    /// A TCP peer, its address canonical.
    Tcp(SocketAddr),
    /// The peer of a Unix socket listener.
    Unix,
}

/// The address a Unix socket's peer and its listener are given wherever
/// one has to be an address: `REMOTE_ADDR` and an ASGI `client`, for an
/// application, since frameworks expect an address there. Loopback,
/// since only processes on the machine reach the socket. Nothing decides
/// trust by it, and no list of addresses is matched against it.
pub const UNIX_ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

impl Peer {
    /// The peer as an address: its own, or the placeholder a Unix
    /// socket's peer is given.
    pub fn address(&self) -> SocketAddr {
        match self {
            Self::Tcp(address) => *address,
            Self::Unix => UNIX_ADDRESS,
        }
    }

    /// Whether it is the peer of a Unix socket listener.
    pub fn is_unix(&self) -> bool {
        matches!(self, Self::Unix)
    }

    /// The client of a request: the address a trusted proxy's headers
    /// gave, when they gave one, and otherwise the connection's peer.
    pub fn client(self, forwarded: Option<SocketAddr>) -> Self {
        forwarded.map_or(self, Self::Tcp)
    }
}

impl std::fmt::Display for Peer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp(address) => write!(formatter, "{address}"),
            Self::Unix => formatter.write_str("unix"),
        }
    }
}

/// Who is trusted: an address range, or a class of addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Network {
    Range(IpAddr, u8),
    Loopback,
    Private,
    Unix,
}

impl Network {
    /// Whether an address lies in it, which a Unix socket's peer, having
    /// no address, never does.
    pub(crate) fn contains(&self, address: IpAddr) -> bool {
        match self {
            Network::Range(network, prefix) => in_range(*network, *prefix, address),
            Network::Loopback => address.to_canonical().is_loopback(),
            Network::Private => is_private(address),
            Network::Unix => false,
        }
    }

    /// Whether a connection's peer is one of its: `unix` is the peers of
    /// Unix socket listeners and no other, and every other entry is TCP
    /// peers alone, so `loopback` does not take a Unix socket's peer for
    /// one of its own.
    pub(crate) fn admits(&self, peer: &Peer) -> bool {
        match (self, peer) {
            (Network::Unix, peer) => peer.is_unix(),
            (_, Peer::Unix) => false,
            (network, Peer::Tcp(address)) => network.contains(address.ip()),
        }
    }
}

/// An address as the edge knows it: an IPv4-mapped IPv6 address, which is
/// what a dual-stack listener gives for an IPv4 client, as the IPv4
/// address it carries. A peer is made canonical once, when its connection
/// is accepted, and an address a forwarding header gives when it is read,
/// so trust, limits, logs and the application all see the one form.
pub(crate) fn canonical(address: SocketAddr) -> SocketAddr {
    SocketAddr::new(address.ip().to_canonical(), address.port())
}

/// Whether `address` lies in the `prefix`-bit network of `network`.
fn in_range(network: IpAddr, prefix: u8, address: IpAddr) -> bool {
    match (network, address) {
        (IpAddr::V4(network), IpAddr::V4(address)) => {
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - u32::from(prefix.min(32)))
            };
            u32::from(network) & mask == u32::from(address) & mask
        }
        (IpAddr::V6(network), IpAddr::V6(address)) => {
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - u32::from(prefix.min(128)))
            };
            u128::from(network) & mask == u128::from(address) & mask
        }
        (IpAddr::V4(network), IpAddr::V6(address)) => match address.to_ipv4_mapped() {
            Some(mapped) => in_range(IpAddr::V4(network), prefix, IpAddr::V4(mapped)),
            None => false,
        },
        (IpAddr::V6(_), IpAddr::V4(_)) => false,
    }
}

/// RFC 1918 and RFC 4193 addresses, and link-local ones.
fn is_private(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => address.is_private() || address.is_link_local(),
        IpAddr::V6(address) => match address.to_ipv4_mapped() {
            Some(mapped) => mapped.is_private() || mapped.is_link_local(),
            None => address.is_unique_local() || address.is_unicast_link_local(),
        },
    }
}

/// Parse an entry of `trusted`, or of another list of peers or clients
/// (a listener's `h2c`, a client class's `addresses`, a maintenance
/// window's `exempt_addresses`): an address, a CIDR range, or a word.
pub(crate) fn parse_network(text: &str) -> Result<Network, String> {
    let text = text.trim();

    match text {
        "loopback" => return Ok(Network::Loopback),
        "private" => return Ok(Network::Private),
        "unix" => return Ok(Network::Unix),
        _ => {}
    }

    // Someone coming from nginx writes its `unix:`. Here that introduces
    // a socket's path, as in an address, so the word is said.

    if text.starts_with("unix:") {
        return Err(format!(
            "{text:?} is not a peer: write \"unix\", with no colon, for the peers of Unix socket \
             listeners"
        ));
    }

    let (address, prefix) = match text.split_once('/') {
        Some((address, prefix)) => {
            let prefix: u8 = prefix
                .parse()
                .map_err(|_| format!("{text:?} is not an address range"))?;
            (address, Some(prefix))
        }
        None => (text, None),
    };

    let address: IpAddr = address
        .parse()
        .map_err(|_| format!("{text:?} is not an address, a range, loopback, private or unix"))?;
    let bits = if address.is_ipv4() { 32 } else { 128 };
    let prefix = prefix.unwrap_or(bits);

    if prefix > bits {
        return Err(format!("{text:?}: the prefix is longer than the address"));
    }

    Ok(Network::Range(address, prefix))
}

/// A list of networks, as `[proxy]` trusted takes them, for other
/// settings that name clients: a listener's h2c (section 6.13).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Networks(Vec<Network>);

impl Networks {
    /// Parse the entries: addresses, ranges, loopback, private or unix.
    pub fn parse(entries: &[String]) -> Result<Self, String> {
        entries
            .iter()
            .map(|entry| parse_network(entry))
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }

    /// Whether a peer lies in one of them.
    pub fn contains(&self, peer: &Peer) -> bool {
        self.0.iter().any(|network| network.admits(peer))
    }
}

/// The compiled `[proxy]` table.
#[derive(Debug, Clone, Default)]
pub struct Trust {
    networks: Vec<Network>,
    headers: Vec<String>,
    recursive: bool,
    consume: bool,
    /// The peers' headers are applied, but they are not proxies for the
    /// connection share and timeouts: a development run's loopback peers
    /// are browsers and test clients as often as a proxy.
    headers_only: bool,
}

/// What the forwarding headers of a trusted peer said.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Resolved {
    /// The client, when a forwarded address was taken.
    pub client: Option<SocketAddr>,
    /// The scheme the client used, when forwarded.
    pub scheme: Option<String>,
    /// The host the client asked for, when forwarded.
    pub host: Option<String>,
    /// The port the client connected to, when forwarded.
    pub port: Option<u16>,
    /// The path prefix the proxy stripped, when forwarded.
    pub prefix: Option<String>,
    /// The request's identifier the proxy gave it, in X-Request-ID, when
    /// well formed (section 4.19).
    pub request_id: Option<String>,
}

/// The longest request identifier a trusted proxy's X-Request-ID may give
/// (section 4.19).
const MAX_REQUEST_ID: usize = 200;

/// A trusted proxy's X-Request-ID, when it is 1 to 200 visible ASCII
/// characters; anything else is passed over and the edge makes its own.
fn request_id(headers: &HeaderMap) -> Option<String> {
    let value = headers.get("x-request-id")?.to_str().ok()?.trim();

    (!value.is_empty()
        && value.len() <= MAX_REQUEST_ID
        && value.bytes().all(|byte| byte.is_ascii_graphic()))
    .then(|| value.to_owned())
}

impl Trust {
    /// What a development run trusts: loopback peers, for every forwarding
    /// header but X-Real-IP, so a proxy on the same machine that mounts
    /// the application under a path (jupyter-server-proxy, code-server)
    /// gets its prefix applied with no setup. Their headers alone: a
    /// loopback peer is as often a browser as a proxy, so it keeps a
    /// client's connection share and timeouts.
    pub fn loopback() -> Self {
        Self {
            networks: vec![Network::Loopback],
            headers: FORWARDING_HEADERS[..6]
                .iter()
                .map(|header| (*header).to_owned())
                .collect(),
            recursive: true,
            consume: false,
            headers_only: true,
        }
    }

    /// What a detour's run trusts (section 13.12): its one peer, the
    /// daemon's edge, which reaches it on its Unix socket, for every
    /// forwarding header X-Real-IP included, and as a proxy. It is
    /// `trusted = ["unix"]` as a listener's `proxy` table would write it.
    pub fn detour() -> Self {
        Self {
            networks: vec![Network::Unix],
            headers: FORWARDING_HEADERS[..7]
                .iter()
                .map(|header| (*header).to_owned())
                .collect(),
            recursive: true,
            consume: false,
            headers_only: false,
        }
    }

    /// What a tunnel's listener trusts (sections 13.17 and 13.18): its
    /// one peer, the tunnel's agent, on loopback for a run's and on a
    /// Unix socket for a named tunnel's, as a proxy, for the client's
    /// address in CF-Connecting-IP, else X-Forwarded-For, and the
    /// scheme. The host is the request's own, which the agent sends as
    /// the public name.
    pub fn tunnel() -> Self {
        Self {
            networks: vec![Network::Loopback, Network::Unix],
            headers: ["cf-connecting-ip", "x-forwarded-for", "x-forwarded-proto"]
                .map(str::to_owned)
                .to_vec(),
            recursive: false,
            consume: false,
            headers_only: false,
        }
    }

    /// Compile the snapshot's proxy settings.
    pub fn from_snapshot(proxy: &pb::Proxy) -> Result<Self, String> {
        let mut networks = Vec::new();

        for entry in &proxy.trusted {
            networks.push(parse_network(entry)?);
        }

        let mut headers = Vec::new();

        for header in &proxy.headers {
            let header = header.trim().to_ascii_lowercase();

            if !FORWARDING_HEADERS.contains(&header.as_str()) {
                return Err(format!("{header:?} is not a forwarding header type"));
            }

            headers.push(header);
        }

        Ok(Self {
            networks,
            headers,
            recursive: proxy.recursive,
            consume: proxy.consume,
            headers_only: false,
        })
    }

    /// Whether a peer is a trusted proxy, for the connection share and
    /// timeouts a proxy gets (section 4.18).
    pub fn trusts(&self, peer: &Peer) -> bool {
        !self.headers_only && self.speaks_for_client(peer)
    }

    /// Whether a peer's forwarding headers are applied.
    fn speaks_for_client(&self, peer: &Peer) -> bool {
        self.networks.iter().any(|network| network.admits(peer))
    }

    /// Apply the headers of a request from `peer`: from an untrusted peer
    /// every forwarding header goes and nothing is resolved; from a
    /// trusted one the configured types are read, then the headers are
    /// kept or consumed as configured.
    pub fn resolve(&self, peer: &Peer, headers: &mut HeaderMap) -> Resolved {
        if !self.speaks_for_client(peer) {
            remove_all(headers);
            return Resolved::default();
        }

        // Each type is read in the configured order, and the first that
        // gives a value wins, so the order of `headers` is the precedence.

        let mut resolved = Resolved {
            request_id: request_id(headers),
            ..Resolved::default()
        };

        for header in &self.headers {
            match header.as_str() {
                "forwarded" => self.read_forwarded(headers, &mut resolved),
                "x-forwarded-for" => self.read_for(headers, &mut resolved),
                "x-forwarded-proto" => read_last(headers, "x-forwarded-proto", |value| {
                    resolved.scheme = resolved.scheme.take().or_else(|| scheme(value));
                }),
                "x-forwarded-host" => read_last(headers, "x-forwarded-host", |value| {
                    resolved.host = resolved.host.take().or_else(|| host(value));
                }),
                "x-forwarded-port" => read_last(headers, "x-forwarded-port", |value| {
                    resolved.port = resolved.port.or_else(|| value.trim().parse().ok());
                }),
                "x-forwarded-prefix" => read_last(headers, "x-forwarded-prefix", |value| {
                    resolved.prefix = resolved.prefix.take().or_else(|| prefix(value));
                }),
                name => {
                    if let Some(name) = CLIENT_ADDRESS_HEADERS.iter().find(|known| **known == name)
                    {
                        read_last(headers, name, |value| {
                            resolved.client = resolved.client.or_else(|| address(value));
                        });
                    }
                }
            }
        }

        // Section 4.7: equivalents of what was applied never reach the
        // application; with consume, nothing forwarded does.

        if self.consume {
            remove_all(headers);
        } else {
            for name in FORWARDING_HEADERS {
                if !self.headers.iter().any(|header| header == name) {
                    headers.remove(name);
                }
            }
        }

        resolved
    }

    /// The Forwarded header (RFC 7239): `for`, `proto` and `host` pairs,
    /// one element per proxy, the nearest last.
    fn read_forwarded(&self, headers: &HeaderMap, resolved: &mut Resolved) {
        let mut elements: Vec<(Option<SocketAddr>, Option<String>, Option<String>)> = Vec::new();

        for value in headers.get_all("forwarded") {
            let Ok(text) = value.to_str() else {
                continue;
            };

            for element in text.split(',') {
                let mut client = None;
                let mut proto = None;
                let mut host_name = None;

                for pair in element.split(';') {
                    let Some((name, value)) = pair.split_once('=') else {
                        continue;
                    };
                    let value = value.trim().trim_matches('"');

                    match name.trim().to_ascii_lowercase().as_str() {
                        "for" => client = address(value),
                        "proto" => proto = scheme(value),
                        "host" => host_name = host(value),
                        _ => {}
                    }
                }

                elements.push((client, proto, host_name));
            }
        }

        if resolved.client.is_none() {
            resolved.client = self.choose(elements.iter().map(|element| element.0));
        }

        if let Some((_, proto, host_name)) = elements.last() {
            if resolved.scheme.is_none() {
                resolved.scheme = proto.clone();
            }

            if resolved.host.is_none() {
                resolved.host = host_name.clone();
            }
        }
    }

    /// X-Forwarded-For: addresses left to right from the client.
    fn read_for(&self, headers: &HeaderMap, resolved: &mut Resolved) {
        let mut chain = Vec::new();

        for value in headers.get_all("x-forwarded-for") {
            if let Ok(text) = value.to_str() {
                chain.extend(text.split(',').map(address));
            }
        }

        if resolved.client.is_none() {
            resolved.client = self.choose(chain.into_iter());
        }
    }

    /// The client from a chain of forwarded addresses: the rightmost, or
    /// with recursion the first from the right that is not itself a
    /// trusted proxy (the leftmost when every one is). An address that
    /// does not parse ends the walk, so a malformed value is never taken
    /// as the client.
    fn choose(&self, chain: impl Iterator<Item = Option<SocketAddr>>) -> Option<SocketAddr> {
        let chain: Vec<Option<SocketAddr>> = chain.collect();
        let mut chosen = None;

        for candidate in chain.iter().rev() {
            let Some(candidate) = candidate else {
                break;
            };
            chosen = Some(*candidate);

            if !self.recursive || !self.trusts(&Peer::Tcp(*candidate)) {
                break;
            }
        }

        chosen
    }
}

fn remove_all(headers: &mut HeaderMap) {
    for name in FORWARDING_HEADERS {
        headers.remove(name);
    }
}

/// Read the last value of a header, which is the one the nearest proxy set.
fn read_last(headers: &HeaderMap, name: &'static str, mut take: impl FnMut(&str)) {
    let last = headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .rfind(|value| !value.is_empty());

    if let Some(value) = last {
        take(value);
    }
}

/// An address as forwarding headers write it: bare, bracketed IPv6, with
/// or without a port, or an RFC 7239 obfuscated or unknown identifier,
/// which gives nothing.
fn address(text: &str) -> Option<SocketAddr> {
    parse_address(text).map(canonical)
}

/// The address `text` writes, as it writes it.
fn parse_address(text: &str) -> Option<SocketAddr> {
    let text = text.trim().trim_matches('"');

    if text.is_empty() || text.starts_with('_') || text == "unknown" {
        return None;
    }

    if let Ok(socket) = text.parse::<SocketAddr>() {
        return Some(socket);
    }

    if let Ok(ip) = text.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, 0));
    }

    if let Some(inner) = text
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        return inner
            .parse::<Ipv6Addr>()
            .ok()
            .map(|ip| SocketAddr::new(IpAddr::V6(ip), 0));
    }

    if let Some((host, port)) = text.rsplit_once(':') {
        let ip: Option<IpAddr> = host.parse::<Ipv4Addr>().ok().map(IpAddr::V4);

        if let (Some(ip), Ok(port)) = (ip, port.parse::<u16>()) {
            return Some(SocketAddr::new(ip, port));
        }
    }

    None
}

fn scheme(text: &str) -> Option<String> {
    match text.trim().to_ascii_lowercase().as_str() {
        "http" => Some("http".to_owned()),
        "https" => Some("https".to_owned()),
        _ => None,
    }
}

/// A host value: a name or address with an optional port, no spaces or
/// control characters.
fn host(text: &str) -> Option<String> {
    let text = text.trim();
    let valid = !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'/' && byte != b'\\');
    valid.then(|| text.to_owned())
}

/// A prefix as a path: starting with a slash, with no trailing one. It
/// is a leading part of the path the client asked for, so it is one a
/// request's path may be (section 4.5), with no encoded slash, backslash
/// or NUL, and it has no `.` or `..` segment, which would make
/// `SCRIPT_NAME` name somewhere other than it says. The proxy's spelling
/// is kept.
fn prefix(text: &str) -> Option<String> {
    let text = text.trim().trim_end_matches('/');
    let valid = text.starts_with('/')
        && text
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'?' && byte != b'#')
        && muru_common::paths::canonical(text)
            .is_ok_and(|path| !path.split('/').any(|segment| matches!(segment, "." | "..")));
    valid.then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;
    use http::header::HeaderName;

    fn trust(trusted: &[&str], headers: &[&str], recursive: bool, consume: bool) -> Trust {
        Trust::from_snapshot(&pb::Proxy {
            trusted: trusted.iter().map(|text| (*text).to_owned()).collect(),
            headers: headers.iter().map(|text| (*text).to_owned()).collect(),
            recursive,
            consume,
        })
        .unwrap()
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();

        for (name, value) in pairs {
            map.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }

        map
    }

    fn peer(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    fn tcp(text: &str) -> Peer {
        Peer::Tcp(peer(text))
    }

    /// On a dual-stack listener an IPv4 client arrives as an IPv4-mapped
    /// IPv6 address: each word and a range match it as they match the
    /// IPv4 address it carries.
    #[test]
    fn an_ipv4_mapped_address_matches_as_its_ipv4_address() {
        let mapped = |text: &str| peer(text).ip();

        assert!(Network::Loopback.contains(mapped("[::ffff:127.0.0.1]:5")));
        assert!(Network::Loopback.contains(mapped("[::ffff:127.9.8.7]:5")));
        assert!(!Network::Loopback.contains(mapped("[::ffff:10.1.1.1]:5")));

        assert!(Network::Private.contains(mapped("[::ffff:192.168.1.9]:5")));
        assert!(Network::Private.contains(mapped("[::ffff:169.254.0.1]:5")));
        assert!(!Network::Private.contains(mapped("[::ffff:203.0.113.9]:5")));

        let range = parse_network("10.0.0.0/8").unwrap();
        assert!(range.contains(mapped("[::ffff:10.1.1.1]:5")));
        assert!(!range.contains(mapped("[::ffff:11.1.1.1]:5")));

        let trust = trust(&["loopback"], &["x-forwarded-for"], true, false);
        assert!(trust.trusts(&tcp("[::ffff:127.0.0.1]:5")));

        // A peer is made canonical when it is accepted, and an address a
        // proxy on a dual-stack listener forwards when it is read.

        assert_eq!(canonical(peer("[::ffff:127.0.0.1]:5")), peer("127.0.0.1:5"));
        assert_eq!(canonical(peer("[::1]:5")), peer("[::1]:5"));

        let mut map = headers(&[("x-forwarded-for", "::ffff:203.0.113.5")]);
        let resolved = trust.resolve(&tcp("127.0.0.1:4"), &mut map);
        assert_eq!(resolved.client, Some(peer("203.0.113.5:0")));
    }

    #[test]
    fn networks_parse_and_match() {
        assert!(
            parse_network("10.0.0.0/8")
                .unwrap()
                .contains(peer("10.9.8.7:1").ip())
        );
        assert!(
            !parse_network("10.0.0.0/8")
                .unwrap()
                .contains(peer("11.0.0.1:1").ip())
        );
        assert!(
            parse_network("192.0.2.1")
                .unwrap()
                .contains(peer("192.0.2.1:5").ip())
        );
        assert!(
            parse_network("loopback")
                .unwrap()
                .contains(peer("[::1]:5").ip())
        );
        assert!(
            parse_network("private")
                .unwrap()
                .contains(peer("172.16.0.9:5").ip())
        );
        assert!(
            parse_network("fd00::/8")
                .unwrap()
                .contains(peer("[fd12::1]:5").ip())
        );
        assert!(
            parse_network("10.0.0.0/8")
                .unwrap()
                .contains(peer("[::ffff:10.1.1.1]:5").ip())
        );
        assert!(parse_network("10.0.0.0/33").is_err());
        assert!(parse_network("somewhere").is_err());
        assert!(
            Trust::from_snapshot(&pb::Proxy {
                headers: vec!["x-forwarded-everything".to_owned()],
                ..Default::default()
            })
            .is_err()
        );
    }

    #[test]
    fn a_trusted_proxys_request_id_stands_when_it_is_well_formed() {
        let trust = trust(&["10.0.0.0/8"], &["x-forwarded-for"], true, false);
        let id = |value: &str, from: &str| {
            trust
                .resolve(&tcp(from), &mut headers(&[("x-request-id", value)]))
                .request_id
        };

        assert_eq!(id("abc-123", "10.0.0.1:4"), Some("abc-123".to_owned()));
        assert_eq!(id("abc-123", "192.0.2.1:4"), None);
        assert_eq!(id("two words", "10.0.0.1:4"), None);
        assert_eq!(id(&"x".repeat(201), "10.0.0.1:4"), None);
        assert_eq!(
            id(&"x".repeat(200), "10.0.0.1:4").map(|id| id.len()),
            Some(200)
        );
        assert_eq!(
            trust
                .resolve(&tcp("10.0.0.1:4"), &mut HeaderMap::new())
                .request_id,
            None
        );
    }

    #[test]
    fn untrusted_peers_lose_every_forwarding_header() {
        let trust = trust(&["10.0.0.0/8"], &["x-forwarded-for"], true, false);
        let mut map = headers(&[("x-forwarded-for", "203.0.113.5"), ("x-real-ip", "1.2.3.4")]);

        let resolved = trust.resolve(&tcp("192.0.2.1:4"), &mut map);
        assert_eq!(resolved, Resolved::default());
        assert!(map.is_empty());
    }

    #[test]
    fn a_network_s_client_address_header_is_a_type_like_any_other() {
        // Issue 1322: CF-Connecting-IP and True-Client-IP each carry one
        // address. Named first, one wins over X-Forwarded-For; not named,
        // it is removed as any other equivalent is.

        for name in ["cf-connecting-ip", "true-client-ip"] {
            let named = trust(&["loopback"], &[name, "x-forwarded-for"], true, false);
            let mut map = headers(&[(name, "203.0.113.9"), ("x-forwarded-for", "198.51.100.1")]);
            let resolved = named.resolve(&tcp("127.0.0.1:4"), &mut map);
            assert_eq!(resolved.client, Some(peer("203.0.113.9:0")), "{name}");
            assert!(map.contains_key(name), "a configured header is kept");

            let unnamed = trust(&["loopback"], &["x-forwarded-for"], true, false);
            let mut map = headers(&[(name, "203.0.113.9"), ("x-forwarded-for", "198.51.100.1")]);
            let resolved = unnamed.resolve(&tcp("127.0.0.1:4"), &mut map);
            assert_eq!(resolved.client, Some(peer("198.51.100.1:0")), "{name}");
            assert!(!map.contains_key(name), "an equivalent not named goes");

            let mut map = headers(&[(name, "203.0.113.9")]);
            let resolved = named.resolve(&tcp("192.0.2.1:4"), &mut map);
            assert_eq!(resolved, Resolved::default(), "{name}");
            assert!(map.is_empty(), "an untrusted peer's is removed");
        }

        // A development run's loopback trust and a detour's take neither.

        for (trust, peer) in [
            (Trust::loopback(), tcp("127.0.0.1:4")),
            (Trust::detour(), Peer::Unix),
        ] {
            let mut map = headers(&[
                ("cf-connecting-ip", "203.0.113.9"),
                ("x-forwarded-proto", "https"),
            ]);
            let resolved = trust.resolve(&peer, &mut map);
            assert_eq!(resolved.client, None);
            assert_eq!(resolved.scheme.as_deref(), Some("https"));
            assert!(!map.contains_key("cf-connecting-ip"));
        }
    }

    #[test]
    fn unix_trusts_the_peers_of_unix_sockets_and_loopback_does_not() {
        // ADR 0142: the two are kinds of their own. A node that trusts
        // loopback for a proxy on a TCP port does not trust a Unix
        // listener's peers with it, and `unix` trusts no TCP peer.

        let forwarded = || headers(&[("x-forwarded-for", "203.0.113.9")]);
        let unix = trust(&["unix"], &["x-forwarded-for"], false, false);
        let loopback = trust(
            &["loopback", "private", "0.0.0.0/0", "::/0"],
            &[],
            false,
            false,
        );

        assert!(unix.trusts(&Peer::Unix));
        assert!(!unix.trusts(&tcp("127.0.0.1:4")));
        assert!(!loopback.trusts(&Peer::Unix));
        assert!(loopback.trusts(&tcp("127.0.0.1:4")));

        let mut map = forwarded();
        let resolved = unix.resolve(&Peer::Unix, &mut map);
        assert_eq!(resolved.client, Some(peer("203.0.113.9:0")));

        let mut map = forwarded();
        let resolved = loopback.resolve(&Peer::Unix, &mut map);
        assert_eq!(resolved, Resolved::default());
        assert!(map.is_empty(), "an untrusted peer's headers are removed");

        // A detour's run trusts its socket's peer and nothing on TCP.

        assert!(Trust::detour().trusts(&Peer::Unix));
        assert!(!Trust::detour().trusts(&tcp("127.0.0.1:4")));

        // The same holds of a listener's h2c clients.

        let clients = |entries: &[&str]| {
            Networks::parse(
                &entries
                    .iter()
                    .map(|entry| (*entry).to_owned())
                    .collect::<Vec<_>>(),
            )
            .unwrap()
        };
        assert!(clients(&["unix"]).contains(&Peer::Unix));
        assert!(!clients(&["loopback"]).contains(&Peer::Unix));
        assert!(!clients(&["unix"]).contains(&tcp("127.0.0.1:4")));

        // What an application is told of a Unix socket's peer is an
        // address all the same.

        assert_eq!(Peer::Unix.address(), peer("127.0.0.1:0"));
    }

    #[test]
    fn unix_with_a_colon_is_refused_naming_the_word() {
        let error = Trust::from_snapshot(&pb::Proxy {
            trusted: vec!["unix:".to_owned()],
            ..pb::Proxy::default()
        })
        .unwrap_err();

        assert!(error.contains("write \"unix\", with no colon"), "{error}");
        assert!(parse_network("unix:/run/muru/http.sock").is_err());
    }

    #[test]
    fn trusted_peers_resolve_the_chain_recursively() {
        let trust = trust(
            &["10.0.0.0/8", "loopback"],
            &["x-forwarded-for", "x-forwarded-proto", "x-forwarded-host"],
            true,
            false,
        );
        let mut map = headers(&[
            ("x-forwarded-for", "203.0.113.5, 10.1.1.1"),
            ("x-forwarded-for", "10.2.2.2"),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-host", "shop.example.com"),
            ("x-real-ip", "198.51.100.9"),
        ]);

        let resolved = trust.resolve(&tcp("127.0.0.1:4"), &mut map);
        assert_eq!(resolved.client, Some(peer("203.0.113.5:0")));
        assert_eq!(resolved.scheme.as_deref(), Some("https"));
        assert_eq!(resolved.host.as_deref(), Some("shop.example.com"));
        assert!(
            map.contains_key("x-forwarded-for"),
            "configured headers are kept"
        );
        assert!(
            !map.contains_key("x-real-ip"),
            "other forwarding headers go"
        );

        let rightmost = Trust {
            recursive: false,
            ..trust.clone()
        };
        let mut map = headers(&[("x-forwarded-for", "203.0.113.5, 10.1.1.1")]);
        assert_eq!(
            rightmost.resolve(&tcp("127.0.0.1:4"), &mut map).client,
            Some(peer("10.1.1.1:0"))
        );

        let consuming = Trust {
            consume: true,
            ..trust
        };
        let mut map = headers(&[("x-forwarded-for", "203.0.113.5")]);
        consuming.resolve(&tcp("127.0.0.1:4"), &mut map);
        assert!(map.is_empty());
    }

    #[test]
    fn the_forwarded_header_is_read_as_rfc_7239_writes_it() {
        let trust = trust(&["loopback"], &["forwarded"], true, false);
        let mut map = headers(&[(
            "forwarded",
            "for=\"[2001:db8::1]:4711\";proto=https;host=shop.example.com, for=127.0.0.1",
        )]);

        let resolved = trust.resolve(&tcp("127.0.0.1:4"), &mut map);
        assert_eq!(resolved.client, Some(peer("[2001:db8::1]:4711")));
        assert_eq!(resolved.scheme, None, "proto came from a farther element");
        assert_eq!(resolved.host, None);

        let mut map = headers(&[("forwarded", "for=_hidden;proto=https")]);
        let resolved = trust.resolve(&tcp("127.0.0.1:4"), &mut map);
        assert_eq!(
            resolved.client, None,
            "an obfuscated identifier gives no address"
        );
        assert_eq!(resolved.scheme.as_deref(), Some("https"));
    }

    #[test]
    fn malformed_values_are_ignored() {
        let trust = trust(
            &["loopback"],
            &[
                "x-forwarded-for",
                "x-forwarded-proto",
                "x-forwarded-port",
                "x-forwarded-prefix",
            ],
            true,
            false,
        );
        let mut map = headers(&[
            ("x-forwarded-for", "not an address"),
            ("x-forwarded-proto", "gopher"),
            ("x-forwarded-port", "lots"),
            ("x-forwarded-prefix", "no-slash"),
        ]);

        let resolved = trust.resolve(&tcp("127.0.0.1:4"), &mut map);
        assert_eq!(resolved, Resolved::default());

        let mut map = headers(&[
            ("x-forwarded-prefix", "/app/"),
            ("x-forwarded-port", "8443"),
        ]);
        let resolved = trust.resolve(&tcp("127.0.0.1:4"), &mut map);
        assert_eq!(resolved.prefix.as_deref(), Some("/app"));
        assert_eq!(resolved.port, Some(8443));
    }
}
