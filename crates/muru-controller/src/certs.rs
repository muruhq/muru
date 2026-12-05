//! The certificate store (design specification section 13.1, ADR 0115):
//! `certs/` in a state directory, beside the file secret store's
//! `secrets/`. An entry is a pair of PEM files, `NAME.pem` (the chain,
//! leaf first) and `NAME-key.pem`, with a record of its kind in
//! `NAME.toml`. The entry `localhost` is the one development
//! certificate, which Muru issues itself: by the local mkcert authority
//! when there is one and self-signed otherwise, for `localhost`,
//! `127.0.0.1`, `::1` and the names each user of the store asks for.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::Context;
use rcgen::{
    CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PKCS_ECDSA_P256_SHA256,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use x509_parser::prelude::GeneralName;

/// The store's directory in a state directory.
pub const DIR: &str = "certs";
/// The entry that is the development certificate; the name is reserved
/// for it.
pub const MANAGED: &str = muru_config::MANAGED_CERTIFICATE;
/// How long an issued certificate is valid.
const VALIDITY: time::Duration = time::Duration::days(365);
/// A certificate with less than this left is replaced.
const RENEW_BEFORE: time::Duration = time::Duration::days(30);
/// At a renewal, a name nobody has asked for in this long is dropped.
const ASKED_WITHIN: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// A name's last asking is written again once it is this old, so that
/// most uses of the certificate write nothing.
const ASKED_STALE: Duration = Duration::from_secs(24 * 60 * 60);
/// How long one process waits for another to finish issuing.
const LOCK_WAIT: Duration = Duration::from_secs(30);
/// Names the development certificate always carries.
const DEFAULT_NAMES: [&str; 3] = ["localhost", "127.0.0.1", "::1"];
/// The file the store's lock is taken on.
const LOCK_FILE: &str = ".lock";

/// What an entry is, which says who may rewrite it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The development certificate, which Muru issues and reissues.
    Managed,
}

impl Kind {
    /// The word for the kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Managed => "managed",
        }
    }
}

/// An entry's record, `NAME.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    kind: Kind,
    /// For the development certificate, each name asked for with when
    /// it was last asked for, Unix seconds.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    asked: BTreeMap<String, u64>,
}

/// Who signed the development certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authority {
    /// The mkcert certificate authority kept in this directory.
    Mkcert(PathBuf),
    /// No authority: the certificate signed itself.
    SelfSigned,
}

/// The development certificate, ready to serve.
#[derive(Debug)]
pub struct Managed {
    /// The certificate, PEM.
    pub certificate: PathBuf,
    /// Its private key, PEM.
    pub key: PathBuf,
    /// The names it covers.
    pub names: Vec<String>,
    /// Who signed it.
    pub authority: Authority,
    /// Whether the certificate there was reused rather than issued.
    pub reused: bool,
}

impl Managed {
    /// One or two lines for the terminal saying what will be served and,
    /// for a self-signed certificate, how to get a trusted one instead.
    pub fn describe(&self) -> String {
        let names = self.names.join(", ");
        let state = if self.reused { "reused" } else { "created" };

        match &self.authority {
            Authority::Mkcert(root) => format!(
                "muru: certificate for {names} issued by the mkcert authority in {} ({state}, {})",
                root.display(),
                self.certificate.display()
            ),
            Authority::SelfSigned => format!(
                "muru: self-signed certificate for {names} ({state}, {}); browsers will warn until it is trusted\n\
                 muru: for a trusted certificate install mkcert (https://mkcert.dev), run mkcert -install and start again",
                self.certificate.display()
            ),
        }
    }
}

/// The names the development certificate is asked to carry for an
/// application: the application's own and every name one label under
/// it. There is no wildcard directly under `localhost`, which browsers
/// do not reliably accept.
pub fn app_names(app: &str) -> [String; 2] {
    [format!("{app}.localhost"), format!("*.{app}.localhost")]
}

/// A certificate store.
#[derive(Debug, Clone, Default)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// The store of the state directory `state`.
    pub fn in_state(state: &Path) -> Store {
        Store {
            dir: state.join(DIR),
        }
    }

    /// The store's directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the entry `name` keeps its certificate and its key.
    pub fn pair(&self, name: &str) -> (PathBuf, PathBuf) {
        (
            self.dir.join(format!("{name}.pem")),
            self.dir.join(format!("{name}-key.pem")),
        )
    }

    /// The files of a certificate as a configuration file names it: its
    /// own, or those of the entry of this store it names. The
    /// development certificate's are given whether or not it has been
    /// issued, since it is issued on demand, and never to the system
    /// daemon (`system`), which does not issue it.
    pub fn files(
        &self,
        certificate: &muru_config::Certificate,
        system: bool,
    ) -> Result<(PathBuf, PathBuf), String> {
        certificate.check()?;

        let name = match certificate {
            muru_config::Certificate::Files(files) => {
                return Ok((PathBuf::from(&files.certificate), PathBuf::from(&files.key)));
            }
            muru_config::Certificate::Store(_) => certificate.entry().unwrap_or_default(),
        };

        let (chain, key) = self.pair(name);

        if name == MANAGED {
            return if system {
                Err(format!(
                    "certs:{MANAGED} is the development certificate, which the system daemon \
                     does not issue; name a certificate of the node's own"
                ))
            } else {
                Ok((chain, key))
            };
        }

        if !chain.is_file() || !key.is_file() {
            return Err(format!(
                "the certificate store {} has no certificate {name}",
                self.dir.display()
            ));
        }

        Ok((chain, key))
    }

    /// The certificate as PEM text, its chain and its key, checked to go
    /// together.
    pub fn read(
        &self,
        certificate: &muru_config::Certificate,
        system: bool,
    ) -> anyhow::Result<(String, String)> {
        let (chain, key) = self
            .files(certificate, system)
            .map_err(anyhow::Error::msg)?;
        let chain_pem = std::fs::read_to_string(&chain)
            .with_context(|| format!("reading {}", chain.display()))?;
        let key_pem =
            std::fs::read_to_string(&key).with_context(|| format!("reading {}", key.display()))?;
        let (parsed_chain, parsed_key) = muru_edge::tls::parse_pem(&chain_pem, &key_pem)?;
        muru_edge::tls::certified_key(parsed_chain, parsed_key)?;
        Ok((chain_pem, key_pem))
    }

    fn record_path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.toml"))
    }

    fn record(&self, name: &str) -> Option<Record> {
        let text = std::fs::read_to_string(self.record_path(name)).ok()?;
        toml::from_str(&text).ok()
    }

    /// The kind of the entry `name`, or none when the store has no such
    /// entry.
    pub fn kind(&self, name: &str) -> Option<Kind> {
        self.record(name).map(|record| record.kind)
    }

    /// The development certificate for its own names and those `asked`
    /// for, issued by mkcert when it is installed. The certificate there
    /// is reused while it carries every name asked for; one that lacks a
    /// name is reissued with it and every name it had, so that two users
    /// of the store never reissue over each other's names; and one near
    /// its expiry is reissued for the names still asked for.
    pub fn managed(&self, asked: &[String]) -> anyhow::Result<Managed> {
        let authority = mkcert_root().map_or(Authority::SelfSigned, Authority::Mkcert);
        self.managed_by(asked, authority, now_unix())
    }

    fn managed_by(
        &self,
        asked: &[String],
        authority: Authority,
        now: u64,
    ) -> anyhow::Result<Managed> {
        let wanted = names(asked)?;
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        let _lock = self.lock()?;
        let (certificate, key) = self.pair(MANAGED);

        let mut record = self
            .record(MANAGED)
            .filter(|record| record.kind == Kind::Managed)
            .unwrap_or(Record {
                kind: Kind::Managed,
                asked: BTreeMap::new(),
            });
        let stale = wanted.iter().any(|name| {
            record
                .asked
                .get(name)
                .is_none_or(|at| now.saturating_sub(*at) >= ASKED_STALE.as_secs())
        });

        for name in &wanted {
            record.asked.insert(name.clone(), now);
        }

        let existing = inspect(&certificate, &key, &authority);

        if let Some(existing) = &existing
            && !existing.expiring
            && wanted.iter().all(|name| existing.names.contains(name))
        {
            if stale {
                self.write_record(&record)?;
            }

            return Ok(Managed {
                certificate,
                key,
                names: existing.names.clone(),
                authority,
                reused: true,
            });
        }

        // A renewal keeps the names asked for of late; a certificate that
        // only lacks a name keeps every name it has.

        let mut issue = wanted.clone();

        let kept: Vec<String> = match &existing {
            Some(existing) if !existing.expiring => existing.names.clone(),
            _ => {
                record
                    .asked
                    .retain(|_, at| now.saturating_sub(*at) < ASKED_WITHIN.as_secs());
                record.asked.keys().cloned().collect()
            }
        };

        for name in kept {
            if !issue.contains(&name) {
                issue.push(name);
            }
        }

        let (certificate_pem, key_pem) = generate(&issue, &authority)?;
        muru_common::files::write_whole_with_mode(&key, key_pem, 0o600)
            .with_context(|| format!("writing {}", key.display()))?;
        muru_common::files::write_whole(&certificate, certificate_pem)
            .with_context(|| format!("writing {}", certificate.display()))?;
        self.write_record(&record)?;

        Ok(Managed {
            certificate,
            key,
            names: issue,
            authority,
            reused: false,
        })
    }

    fn write_record(&self, record: &Record) -> anyhow::Result<()> {
        let path = self.record_path(MANAGED);
        let text = toml::to_string(record).context("writing the certificate's record")?;
        muru_common::files::write_whole(&path, text)
            .with_context(|| format!("writing {}", path.display()))
    }

    /// The store's lock, held until the value is dropped, so that two
    /// processes never issue at once.
    fn lock(&self) -> anyhow::Result<Lock> {
        let path = self.dir.join(LOCK_FILE);

        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        let began = Instant::now();

        while !crate::fdpass::try_lock(file.as_raw_fd(), true)
            .with_context(|| format!("locking {}", path.display()))?
        {
            anyhow::ensure!(
                began.elapsed() < LOCK_WAIT,
                "another process has held the certificate store's lock ({}) for {} seconds",
                path.display(),
                LOCK_WAIT.as_secs()
            );
            std::thread::sleep(Duration::from_millis(50));
        }

        Ok(Lock { file })
    }
}

/// The store's lock; closing the file releases it.
struct Lock {
    file: std::fs::File,
}

impl Drop for Lock {
    fn drop(&mut self) {
        crate::fdpass::unlock(self.file.as_raw_fd());
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Where mkcert keeps its authority, when one is installed: CAROOT from the
/// environment (which mkcert itself honours exclusively), else what
/// `mkcert -CAROOT` prints, else mkcert's default location.
pub fn mkcert_root() -> Option<PathBuf> {
    if let Some(root) = env_path("CAROOT") {
        return has_authority(&root).then_some(root);
    }

    if let Ok(output) = Command::new("mkcert").arg("-CAROOT").output()
        && output.status.success()
    {
        let printed = String::from_utf8_lossy(&output.stdout).trim().to_owned();

        if !printed.is_empty() {
            let root = PathBuf::from(printed);

            if has_authority(&root) {
                return Some(root);
            }
        }
    }

    let home = env_path("HOME")?;

    let default = if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join("mkcert")
    } else {
        env_path("XDG_DATA_HOME")
            .unwrap_or_else(|| home.join(".local").join("share"))
            .join("mkcert")
    };
    has_authority(&default).then_some(default)
}

fn has_authority(root: &Path) -> bool {
    root.join("rootCA.pem").is_file() && root.join("rootCA-key.pem").is_file()
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The default names followed by those asked for, without repeats.
fn names(asked: &[String]) -> anyhow::Result<Vec<String>> {
    let mut names: Vec<String> = DEFAULT_NAMES
        .iter()
        .map(|name| (*name).to_owned())
        .collect();

    for name in asked {
        let name = name.trim().trim_end_matches('.').to_ascii_lowercase();
        anyhow::ensure!(!name.is_empty(), "a certificate needs a host name");
        anyhow::ensure!(
            name.parse::<IpAddr>().is_ok()
                || name.split('.').all(|label| {
                    !label.is_empty()
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'*')
                }),
            "{name:?} is not a host name or address"
        );

        if !names.contains(&name) {
            names.push(name);
        }
    }

    Ok(names)
}

/// What the certificate there is.
struct Existing {
    /// The names it covers.
    names: Vec<String>,
    /// Whether it is close to its expiry.
    expiring: bool,
}

/// The certificate there, when it and its key can be read and it was
/// signed by the current authority.
fn inspect(certificate: &Path, key: &Path, authority: &Authority) -> Option<Existing> {
    let pem = std::fs::read(certificate).ok()?;
    let key_pem = std::fs::read_to_string(key).ok()?;
    KeyPair::from_pem(&key_pem).ok()?;
    let (_, parsed) = x509_parser::pem::parse_x509_pem(&pem).ok()?;
    let cert = parsed.parse_x509().ok()?;
    let not_after =
        OffsetDateTime::from_unix_timestamp(cert.validity().not_after.timestamp()).ok()?;

    let names: Vec<String> = cert
        .subject_alternative_name()
        .ok()??
        .value
        .general_names
        .iter()
        .filter_map(|name| match name {
            GeneralName::DNSName(dns) => Some(dns.to_ascii_lowercase()),
            GeneralName::IPAddress(bytes) => match bytes.len() {
                4 => <[u8; 4]>::try_from(*bytes)
                    .ok()
                    .map(|octets| IpAddr::from(octets).to_string()),
                16 => <[u8; 16]>::try_from(*bytes)
                    .ok()
                    .map(|octets| IpAddr::from(octets).to_string()),
                _ => None,
            },
            _ => None,
        })
        .collect();

    let signed_by_current = match authority {
        Authority::SelfSigned => cert.issuer().as_raw() == cert.subject().as_raw(),
        Authority::Mkcert(root) => {
            let ca_pem = std::fs::read(root.join("rootCA.pem")).ok()?;
            let (_, ca) = x509_parser::pem::parse_x509_pem(&ca_pem).ok()?;
            let ca = ca.parse_x509().ok()?;
            cert.issuer().as_raw() == ca.subject().as_raw()
        }
    };

    signed_by_current.then_some(Existing {
        names,
        expiring: not_after - OffsetDateTime::now_utc() < RENEW_BEFORE,
    })
}

/// Make a certificate for the names, signed by the authority, as PEM text:
/// the certificate, then its key.
fn generate(names: &[String], authority: &Authority) -> anyhow::Result<(String, String)> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).context("generating a key")?;
    let mut params =
        CertificateParams::new(names.to_vec()).context("the certificate names are not valid")?;
    let now = OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::hours(1);
    params.not_after = now + VALIDITY;
    let mut subject = DistinguishedName::new();
    subject.push(DnType::OrganizationName, "muru development certificate");
    subject.push(DnType::CommonName, "muru development certificate");
    params.distinguished_name = subject;
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];

    let certificate = match authority {
        Authority::SelfSigned => params
            .self_signed(&key)
            .context("signing the certificate")?,
        Authority::Mkcert(root) => {
            params.use_authority_key_identifier_extension = true;
            let ca_pem = std::fs::read_to_string(root.join("rootCA.pem"))
                .with_context(|| format!("reading the mkcert authority in {}", root.display()))?;
            let ca_key =
                std::fs::read_to_string(root.join("rootCA-key.pem")).with_context(|| {
                    format!("reading the mkcert authority key in {}", root.display())
                })?;
            let ca_key =
                KeyPair::from_pem(&ca_key).context("the mkcert authority key is not usable")?;
            let issuer = Issuer::from_ca_cert_pem(&ca_pem, ca_key)
                .context("the mkcert authority certificate is not usable")?;
            params
                .signed_by(&key, &issuer)
                .context("signing the certificate with the mkcert authority")?
        }
    };

    Ok((certificate.pem(), key.serialize_pem()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 60 * 60;

    fn store(label: &str) -> Store {
        let state = std::env::temp_dir().join(format!(
            "muru-certs-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos())
        ));
        std::fs::create_dir_all(&state).expect("temp dir");
        Store::in_state(&state)
    }

    fn remove(store: &Store) {
        if let Some(state) = store.dir().parent() {
            let _ = std::fs::remove_dir_all(state);
        }
    }

    /// A throwaway authority laid out as mkcert lays out its own.
    fn fake_mkcert(dir: &Path) {
        let key = KeyPair::generate().expect("ca key");
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
        params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let mut subject = DistinguishedName::new();
        subject.push(DnType::OrganizationName, "test authority");
        subject.push(DnType::CommonName, "test authority");
        params.distinguished_name = subject;
        let cert = params.self_signed(&key).expect("ca cert");
        std::fs::write(dir.join("rootCA.pem"), cert.pem()).expect("write ca");
        std::fs::write(dir.join("rootCA-key.pem"), key.serialize_pem()).expect("write ca key");
    }

    fn asking(store: &Store, asked: &[&str], authority: &Authority, now: u64) -> Managed {
        let asked: Vec<String> = asked.iter().map(|name| (*name).to_owned()).collect();
        store
            .managed_by(&asked, authority.clone(), now)
            .expect("certificate")
    }

    #[test]
    fn names_add_hosts_once_and_reject_nonsense() {
        let chosen = names(&["Shop.localhost".to_owned(), "localhost".to_owned()]).expect("names");
        assert_eq!(chosen, ["localhost", "127.0.0.1", "::1", "shop.localhost"]);
        assert!(names(&["not a host".to_owned()]).is_err());
        assert!(names(&[String::new()]).is_err());
        assert_eq!(app_names("shop"), ["shop.localhost", "*.shop.localhost"]);
    }

    #[test]
    fn the_certificate_is_issued_once_and_reused() {
        let store = store("self");
        let first = asking(&store, &[], &Authority::SelfSigned, 0);
        assert!(!first.reused);
        assert_eq!(first.certificate, store.dir().join("localhost.pem"));
        assert_eq!(first.key, store.dir().join("localhost-key.pem"));
        assert_eq!(store.kind(MANAGED), Some(Kind::Managed));
        assert_eq!(store.kind("other"), None);

        let (chain, key) =
            muru_edge::tls::load_pem_files(&first.certificate, &first.key).expect("loads");
        muru_edge::tls::server_config(chain, key).expect("serves");

        let again = asking(&store, &[], &Authority::SelfSigned, 0);
        assert!(again.reused);
        assert_eq!(again.names, ["localhost", "127.0.0.1", "::1"]);
        remove(&store);
    }

    #[test]
    fn a_reference_names_files_or_an_entry_that_is_there() {
        let store = store("files");
        let entry = |name: &str| muru_config::Certificate::Store(format!("certs:{name}"));

        // The development certificate need not be there, and is never
        // the system daemon's.

        let (chain, key) = store
            .files(&entry(MANAGED), false)
            .expect("issued on demand");
        assert_eq!(chain, store.dir().join("localhost.pem"));
        assert_eq!(key, store.dir().join("localhost-key.pem"));
        let refused = store.files(&entry(MANAGED), true).expect_err("refused");
        assert!(
            refused.contains("the system daemon does not issue"),
            "{refused}"
        );

        // Any other entry is refused until both its files are there.

        let missing = store
            .files(&entry("shop-test"), false)
            .expect_err("missing");
        assert!(
            missing.contains("has no certificate shop-test"),
            "{missing}"
        );
        asking(&store, &[], &Authority::SelfSigned, 0);
        let (chain, key) = store.pair(MANAGED);
        std::fs::copy(chain, store.dir().join("shop-test.pem")).expect("copied");
        std::fs::copy(key, store.dir().join("shop-test-key.pem")).expect("copied");
        assert!(store.read(&entry("shop-test"), true).is_ok());
        assert!(store.files(&entry("Shop"), false).is_err());

        let files = muru_config::Certificate::Files(muru_config::HostTls {
            certificate: "/etc/tls/a.pem".to_owned(),
            key: "/etc/tls/a-key.pem".to_owned(),
        });
        assert_eq!(
            store.files(&files, true).expect("as given").0,
            PathBuf::from("/etc/tls/a.pem")
        );
        remove(&store);
    }

    #[test]
    fn its_names_grow_and_a_new_authority_keeps_them() {
        let store = store("names");
        let none = Authority::SelfSigned;
        assert!(!asking(&store, &["shop.localhost"], &none, 0).reused);

        // Another project's names are added, and neither then reissues
        // over the other's.

        let wider = asking(&store, &["blog.localhost", "*.blog.localhost"], &none, 0);
        assert!(!wider.reused);
        assert!(wider.names.contains(&"shop.localhost".to_owned()));
        assert!(asking(&store, &["shop.localhost"], &none, 0).reused);
        assert!(asking(&store, &["blog.localhost"], &none, 0).reused);

        let root = store.dir().join("ca");
        std::fs::create_dir_all(&root).expect("ca dir");
        fake_mkcert(&root);
        let issued = asking(&store, &[], &Authority::Mkcert(root.clone()), 0);
        assert!(!issued.reused);
        assert!(issued.names.contains(&"*.blog.localhost".to_owned()));
        assert!(asking(&store, &[], &Authority::Mkcert(root), 0).reused);
        remove(&store);
    }

    #[test]
    fn a_renewal_keeps_the_names_asked_for_of_late() {
        let store = store("renew");
        let none = Authority::SelfSigned;
        asking(&store, &["old.localhost"], &none, 0);
        asking(&store, &["shop.localhost"], &none, 80 * DAY);

        // A certificate that cannot be read stands for one near its
        // expiry: what is issued then is for the names still asked for.

        std::fs::write(store.pair(MANAGED).0, "").expect("emptied");
        let renewed = asking(&store, &["blog.localhost"], &none, 100 * DAY);
        assert!(!renewed.reused);
        assert_eq!(
            renewed.names,
            [
                "localhost",
                "127.0.0.1",
                "::1",
                "blog.localhost",
                "shop.localhost"
            ]
        );
        remove(&store);
    }
}
