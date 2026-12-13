//! The addresses Muru listens on, as a configuration file or a flag
//! writes them. Each is parsed here, once, so everything that later asks
//! what kind of address it is sees one form.

use std::net::{AddrParseError, SocketAddr};

/// An address as everything after the parse knows it: an IPv4-mapped
/// IPv6 address as the IPv4 address it carries, so `[::ffff:127.0.0.1]`
/// is the loopback address `127.0.0.1` to every test made of it (issue
/// 1334).
pub fn canonical(address: SocketAddr) -> SocketAddr {
    SocketAddr::new(address.ip().to_canonical(), address.port())
}

/// Parse `IP:PORT` as a listener's, a dashboard's or a metrics address
/// is written, in its canonical form.
pub fn tcp(text: &str) -> Result<SocketAddr, AddrParseError> {
    text.parse().map(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mapped_address_is_parsed_as_the_ipv4_address_it_carries() {
        let address = tcp("[::ffff:127.0.0.1]:9080").unwrap();

        assert_eq!(address, "127.0.0.1:9080".parse().unwrap());
        assert!(address.ip().is_loopback());
        assert!(address.is_ipv4());

        assert_eq!(
            tcp("[::ffff:192.0.2.7]:80").unwrap(),
            "192.0.2.7:80".parse().unwrap()
        );
    }

    #[test]
    fn other_addresses_are_parsed_as_written() {
        for written in ["127.0.0.1:9080", "0.0.0.0:80", "[::1]:9080", "[::]:443"] {
            assert_eq!(tcp(written).unwrap(), written.parse().unwrap());
        }

        assert!(tcp("localhost:80").is_err());
        assert!(tcp("127.0.0.1").is_err());
    }
}
