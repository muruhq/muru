//! The addresses Muru listens on, as a configuration file or a flag
//! writes them. Each is parsed here, once, so everything that later asks
//! what kind of address it is sees one form: `IP:PORT`, or a Unix socket
//! as `unix:` and its absolute path (design specification section 4.2).

use std::fmt;
use std::net::{AddrParseError, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// The backlog of a listener's socket (section 4.2, issue 1355): the
/// most the system allows, which a negative number asks for on Linux
/// (`net.core.somaxconn`, 4096 unless set) and on macOS
/// (`kern.ipc.somaxconn`, 128 unless set). The 128 the standard library
/// and tokio give a TCP listener is what a burst of new connections
/// fills while the edge is busy for a moment. A TCP client's kernel
/// then sends its SYN again a second later; a connect to a Unix socket
/// whose backlog is full fails at once, so a proxy that opens a
/// connection for each request turns that moment into failed requests.
pub const BACKLOG: i32 = -1;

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

/// What introduces a Unix socket in an address, as an upstream's does
/// (section 4.13).
pub const UNIX_PREFIX: &str = "unix:";

/// The directory of a daemon's runtime location that holds the sockets
/// of the listeners its file names with a bare name (section 13.8).
pub const LISTENERS_DIR: &str = "l";

/// The directory of a runtime location that holds the sockets Muru makes
/// for tunnels, whose names are Muru's own (section 13.8).
pub const TUNNELS_DIR: &str = "t";

/// The longest bare name of a listener's socket, in bytes, so that its
/// path fits under every default runtime location (section 13.8).
pub const NAME_LIMIT: usize = 29;

/// The longest path a Unix socket can be bound at, in bytes: `sun_path`
/// less the NUL that ends it, 107 on Linux and 103 on macOS.
pub const PATH_LIMIT: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

/// The mode a listener's socket is given when none is stated: its owner
/// and its group connect, and no one else.
pub const DEFAULT_MODE: u32 = 0o660;

/// The address of a listener, as everything names it once its
/// configuration has been read: `IP:PORT`, or `unix:` and the absolute
/// path of its socket.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Address {
    /// A TCP address.
    Tcp(SocketAddr),
    /// The absolute path of a Unix socket.
    Unix(PathBuf),
}

impl Address {
    /// The TCP address, when it is one.
    pub fn tcp(&self) -> Option<SocketAddr> {
        match self {
            Self::Tcp(address) => Some(*address),
            Self::Unix(_) => None,
        }
    }

    /// The socket's path, when it is a Unix socket.
    pub fn unix(&self) -> Option<&Path> {
        match self {
            Self::Tcp(_) => None,
            Self::Unix(path) => Some(path),
        }
    }

    /// Whether it is a Unix socket.
    pub fn is_unix(&self) -> bool {
        matches!(self, Self::Unix(_))
    }
}

impl From<SocketAddr> for Address {
    fn from(address: SocketAddr) -> Self {
        Self::Tcp(canonical(address))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp(address) => write!(formatter, "{address}"),
            Self::Unix(path) => write!(formatter, "{UNIX_PREFIX}{}", path.display()),
        }
    }
}

impl FromStr for Address {
    type Err = String;

    /// Parse an address as it is named once resolved: `IP:PORT`, or
    /// `unix:` and an absolute path. A bare name is not one; that is
    /// [`Written`]'s to resolve.
    fn from_str(text: &str) -> Result<Self, String> {
        match Written::parse(text)? {
            Written::Tcp(address) => Ok(Self::Tcp(address)),
            Written::Path(path) => Ok(Self::Unix(path)),
            Written::Name(name) => Err(format!(
                "{UNIX_PREFIX}{name} is a name, not the path of a socket"
            )),
        }
    }
}

/// A listener's address as its configuration writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    /// `IP:PORT`.
    Tcp(SocketAddr),
    /// `unix:/absolute/path`.
    Path(PathBuf),
    /// `unix:NAME`, a socket in the daemon's own directory for them.
    Name(String),
}

impl Written {
    /// Parse `IP:PORT`, `unix:/absolute/path` or `unix:NAME`. The error
    /// says what is wrong with the address, for the caller to put the
    /// address in front of.
    pub fn parse(text: &str) -> Result<Self, String> {
        let Some(path) = text.strip_prefix(UNIX_PREFIX) else {
            return tcp(text)
                .map(Self::Tcp)
                .map_err(|_| format!("is not IP:PORT, or {UNIX_PREFIX} and a socket's path"));
        };

        if path.is_empty() {
            return Err(format!(
                "names no socket: give {UNIX_PREFIX}/absolute/path, or {UNIX_PREFIX}NAME for a \
                 socket in the daemon's runtime directory"
            ));
        }

        if path.contains('\0') {
            return Err("has a NUL in its path".to_owned());
        }

        if path.starts_with('/') {
            return Ok(Self::Path(PathBuf::from(path)));
        }

        // A daemon's working directory is / under systemd, so a relative
        // path has no meaning of its own: only a bare name is taken, as
        // a socket in the daemon's directory for them.

        if path.contains('/') {
            return Err(format!(
                "is a relative path: give {UNIX_PREFIX}/absolute/path, or {UNIX_PREFIX}NAME with \
                 no / for a socket in the daemon's runtime directory"
            ));
        }

        check_name(path)?;
        Ok(Self::Name(path.to_owned()))
    }

    /// Whether it is a Unix socket.
    pub fn is_unix(&self) -> bool {
        !matches!(self, Self::Tcp(_))
    }

    /// The address it stands for, a bare name being a socket in
    /// `directory`, the daemon's directory of listener sockets.
    pub fn resolve(&self, directory: &Path) -> Address {
        match self {
            Self::Tcp(address) => Address::Tcp(*address),
            Self::Path(path) => Address::Unix(path.clone()),
            Self::Name(name) => Address::Unix(directory.join(name)),
        }
    }
}

/// Check a bare name of a listener's socket: 1 to 29 characters of
/// `[a-z0-9._-]`, not starting with a dot.
fn check_name(name: &str) -> Result<(), String> {
    let allowed = |byte: u8| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
    };

    if name.len() > NAME_LIMIT || name.starts_with('.') || !name.bytes().all(allowed) {
        return Err(format!(
            "has a socket name that is not 1 to {NAME_LIMIT} characters of a to z, 0 to 9, \
             ., _ and -, not starting with a dot"
        ));
    }

    Ok(())
}

/// Check that a Unix socket can be bound at `path`: a longer path fails
/// in the bind with an error that says nothing of its length.
pub fn check_path_length(path: &Path) -> Result<(), String> {
    let length = path.as_os_str().len();

    if length > PATH_LIMIT {
        return Err(format!(
            "the socket's path {} is {length} bytes long, past the {PATH_LIMIT} this platform \
             allows a Unix socket's path",
            path.display()
        ));
    }

    Ok(())
}

/// Parse a socket's mode as a file writes it: octal digits, such as
/// `0660` or `660`, of the permission bits alone.
pub fn parse_mode(text: &str) -> Result<u32, String> {
    let digits = text.strip_prefix("0o").unwrap_or(text);

    match u32::from_str_radix(digits, 8) {
        Ok(mode) if !digits.is_empty() && mode <= 0o777 => Ok(mode),
        _ => Err(format!(
            "{text:?} is not a mode: give the permission bits in octal, such as \"0660\""
        )),
    }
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

    #[test]
    fn a_unix_address_is_an_absolute_path_or_a_bare_name() {
        assert_eq!(
            Written::parse("unix:/run/muru/http.sock"),
            Ok(Written::Path(PathBuf::from("/run/muru/http.sock")))
        );
        assert_eq!(
            Written::parse("unix:http.sock"),
            Ok(Written::Name("http.sock".to_owned()))
        );
        assert_eq!(
            Written::parse("127.0.0.1:80"),
            Ok(Written::Tcp("127.0.0.1:80".parse().unwrap()))
        );

        // A name of 29 characters is the longest.

        assert!(Written::parse(&format!("unix:{}", "a".repeat(NAME_LIMIT))).is_ok());

        for refused in [
            "unix:".to_owned(),
            "unix:run/http.sock".to_owned(),
            "unix:./http.sock".to_owned(),
            "unix:../http.sock".to_owned(),
            "unix:.hidden".to_owned(),
            "unix:Http.sock".to_owned(),
            "unix:http sock".to_owned(),
            "unix:@abstract".to_owned(),
            format!("unix:{}", "a".repeat(NAME_LIMIT + 1)),
            "http.sock".to_owned(),
        ] {
            assert!(Written::parse(&refused).is_err(), "{refused}");
        }

        assert!(
            Written::parse("unix:run/http.sock")
                .unwrap_err()
                .contains("relative path")
        );
    }

    #[test]
    fn a_bare_name_resolves_into_the_directory_and_is_named_by_its_path() {
        let directory = Path::new("/run/muru/l");
        let resolved = Written::parse("unix:http.sock").unwrap().resolve(directory);

        assert_eq!(resolved, Address::Unix("/run/muru/l/http.sock".into()));
        assert_eq!(resolved.to_string(), "unix:/run/muru/l/http.sock");
        assert_eq!(resolved.to_string().parse::<Address>(), Ok(resolved));

        let written = Written::parse("unix:/srv/http.sock").unwrap();
        assert_eq!(
            written.resolve(directory).to_string(),
            "unix:/srv/http.sock"
        );

        // Once resolved, a name is not an address.

        assert!("unix:http.sock".parse::<Address>().is_err());
        assert_eq!(
            "[::ffff:127.0.0.1]:80".parse::<Address>(),
            Ok(Address::Tcp("127.0.0.1:80".parse().unwrap()))
        );
    }

    #[test]
    fn a_path_longer_than_the_platform_allows_is_refused_with_the_limit() {
        let fits = PathBuf::from(format!("/{}", "s".repeat(PATH_LIMIT - 1)));
        let long = PathBuf::from(format!("/{}", "s".repeat(PATH_LIMIT)));

        assert_eq!(check_path_length(&fits), Ok(()));

        let error = check_path_length(&long).unwrap_err();
        assert!(
            error.contains(&format!("{} bytes long", PATH_LIMIT + 1)),
            "{error}"
        );
        assert!(error.contains(&format!("past the {PATH_LIMIT}")), "{error}");
    }

    #[test]
    fn the_longest_name_fits_under_every_default_runtime_location() {
        // Section 13.8's table: the location, `/l/` or `/t/`, and a name
        // of 29 bytes, against the smaller limit where the location is
        // macOS's and the larger where it is Linux's.

        let name = NAME_LIMIT + "/l/".len();

        for (location, limit) in [
            ("/tmp/muru-501", 103),
            ("/tmp/muru-501/instances/abcdefghijklmnopqrstuvwx", 103),
            ("/run/muru", 107),
            ("/run/muru/instances/abcdefghijklmnopqrstuvwx", 107),
            ("/run/user/1000/muru", 107),
            (
                "/run/user/4294967295/muru/instances/abcdefghijklmnopqrstuvwx",
                107,
            ),
            ("/tmp/muru-4294967295", 107),
        ] {
            assert!(location.len() + name <= limit, "{location}");
        }
    }

    #[test]
    fn a_mode_is_octal_permission_bits() {
        assert_eq!(parse_mode("0660"), Ok(0o660));
        assert_eq!(parse_mode("660"), Ok(0o660));
        assert_eq!(parse_mode("0o600"), Ok(0o600));
        assert_eq!(parse_mode("0666"), Ok(0o666));

        for refused in ["", "rw-rw----", "0888", "1660", "07777"] {
            assert!(parse_mode(refused).is_err(), "{refused}");
        }
    }
}
