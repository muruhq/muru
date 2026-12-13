//! The quick tunnel of `muructl run --tunnel` (design specification
//! section 13.17, issue 1322): a public HTTPS address for the run, from
//! a `cloudflared` quick tunnel this process supervises, behind a gate
//! of entry links. The tunnel module of `muru-controller` runs the
//! agent and the edge holds the gate; this is what joins them to a run.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use muru_controller::tunnel::{Event, Origin, Setting, StartError, State, Tunnel};
use muru_edge::tunnel::{Access, Gate};
use muru_proto::admin::v1 as pb;

/// The variable that gives workers, the host, commands and services the
/// tunnel's address.
pub const URL_VARIABLE: &str = "MURU_TUNNEL_URL";

/// How long the entry link a run prints when its tunnel comes up can be
/// used for: long enough to pass it on.
pub const FIRST_LINK_VALID: Duration = Duration::from_secs(600);

/// How long an entry link `muructl preview` asks for can be used for
/// when the command does not say, as a release preview's.
pub const LINK_VALID: Duration = Duration::from_secs(60);

/// The longest an entry link can be used for.
pub const LINK_VALID_MOST: Duration = Duration::from_secs(3600);

/// What a run says with each new address: the agent is ready before the
/// address is. Tried against a quick tunnel, the name was not yet in
/// the DNS when the agent first said it was ready, Cloudflare's edge
/// answered some requests with a 530 for some 20 seconds more, and a
/// resolver asked too soon remembered that the name did not exist for
/// the zone's 60 seconds. Nothing the agent reports tells when that is
/// over, and asking the name of the system's resolver to find out would
/// be the early question that makes it remember.
pub const SETTLING: &str = "a new tunnel's address can take up to a minute to answer: asked \
     for sooner, its name may be reported as not existing";

/// What the loop last saw of the tunnel.
#[derive(Debug, Clone)]
struct Seen {
    state: State,
    hostname: Option<String>,
    pid: Option<u32>,
    restarts: u64,
}

/// The tunnel as the admin socket, the dashboard and the loop share it.
#[derive(Debug)]
pub struct View {
    gate: Arc<Gate>,
    provider: muru_config::TunnelProvider,
    /// Whether the run's toolbar is on, which an entry link gives a
    /// browser through an open tunnel.
    toolbar: bool,
    seen: Mutex<Seen>,
}

/// A run's tunnel, shared.
pub type Shared = Arc<View>;

/// The gate a tunnel table asks for.
pub fn gate(table: &muru_config::RunTunnel) -> Arc<Gate> {
    let access = match table.access.unwrap_or_default() {
        muru_config::TunnelAccess::Link => Access::Link,
        muru_config::TunnelAccess::Open => Access::Open,
    };

    Arc::new(Gate::new(access, &table.open_paths))
}

/// A duration as a link's validity is said: 10m, 90s, 1h.
fn brief(duration: Duration) -> String {
    let seconds = duration.as_secs();

    match seconds {
        seconds if seconds >= 3600 && seconds % 3600 == 0 => format!("{}h", seconds / 3600),
        seconds if seconds >= 60 && seconds % 60 == 0 => format!("{}m", seconds / 60),
        seconds => format!("{seconds}s"),
    }
}

impl View {
    /// The tunnel's public address, while it is up.
    pub fn url(&self) -> Option<String> {
        self.seen
            .lock()
            .expect("tunnel poisoned")
            .hostname
            .as_ref()
            .map(|hostname| format!("https://{hostname}"))
    }

    /// Whether requests through the tunnel need an entry link.
    pub fn gated(&self) -> bool {
        self.gate.access() == Access::Link
    }

    /// Whether an entry link is worth giving: the gate asks for one, or
    /// the tunnel is open and the toolbar is on, which only a browser
    /// that entered gets (issue 1329).
    pub fn gives_links(&self) -> bool {
        self.gated() || self.toolbar
    }

    /// A new one-time entry link that lasts `valid_for`, while the
    /// tunnel is up.
    pub fn link(&self, valid_for: Duration) -> Option<String> {
        let url = self.url()?;
        Some(format!("{url}{}", self.gate.mint(valid_for)))
    }

    /// Who can reach the run through the tunnel, as its lines say.
    pub fn reached_by(&self) -> String {
        match (self.gate.access(), self.gate.open_paths()) {
            (Access::Open, _) => "open to anyone who has the address".to_owned(),
            (Access::Link, []) => "open to link holders".to_owned(),
            (Access::Link, paths) => {
                format!("open to link holders and {}", paths.join(", "))
            }
        }
    }

    /// The lines a run says when its tunnel comes up, the first time and
    /// with each new address: the address and who it is open to, and an
    /// entry link when the gate asks for one, or for the toolbar when
    /// the tunnel is open. None while it is down.
    pub fn lines(&self) -> Vec<String> {
        let Some(url) = self.url() else {
            return Vec::new();
        };

        let mut lines = vec![format!(
            "tunnel {url} ({} quick tunnel, {})",
            self.provider,
            self.reached_by()
        )];

        if let (true, Some(link)) = (self.gives_links(), self.link(FIRST_LINK_VALID)) {
            let what = if self.gated() {
                "tunnel entry link"
            } else {
                "tunnel entry link for the toolbar"
            };

            lines.push(format!(
                "{what}, one use, valid {}: {link}",
                brief(FIRST_LINK_VALID)
            ));
            lines.push("more entry links: muructl preview --print".to_owned());
        }

        lines.push(SETTLING.to_owned());
        lines
    }

    /// The tunnel as the dashboard's header shows it: its address while
    /// it is up, else its state.
    pub fn shown(&self) -> String {
        let seen = self.seen.lock().expect("tunnel poisoned");

        match (&seen.state, &seen.hostname) {
            (State::Up, Some(hostname)) => format!("https://{hostname}"),
            (state, _) => state.as_str().to_owned(),
        }
    }

    /// The tunnel as status gives it: its address and state, never a
    /// link.
    pub fn status(&self) -> pb::TunnelStatus {
        let seen = self.seen.lock().expect("tunnel poisoned").clone();

        pb::TunnelStatus {
            url: seen
                .hostname
                .map(|hostname| format!("https://{hostname}"))
                .unwrap_or_default(),
            state: seen.state.as_str().to_owned(),
            provider: self.provider.to_string(),
            access: match self.gate.access() {
                Access::Link => "link".to_owned(),
                Access::Open => "open".to_owned(),
            },
            open_paths: self.gate.open_paths().to_vec(),
            pid: seen.pid.unwrap_or(0),
            restarts: seen.restarts,
        }
    }
}

/// Where the tunnel's agent is, as the tunnel table names it, checked
/// before anything is built so a missing one stops the run at once.
pub fn find(table: &muru_config::RunTunnel, project: &Path) -> anyhow::Result<()> {
    muru_controller::tunnel::find(
        table.command.as_deref(),
        project,
        std::env::var_os("PATH").as_deref(),
    )
    .map(|_| ())
    .map_err(|error| anyhow::anyhow!("--tunnel: {error}"))
}

/// Bind the loopback listener the tunnel's agent sends its requests to,
/// on a port the system chooses.
pub fn bind() -> anyhow::Result<std::net::TcpListener> {
    use anyhow::Context as _;

    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .context("binding the tunnel's loopback listener")
}

/// Set or clear the tunnel's address in an environment.
pub fn set_env(env: &mut Vec<(String, String)>, url: Option<&str>) {
    env.retain(|(name, _)| name != URL_VARIABLE);

    if let Some(url) = url {
        env.push((URL_VARIABLE.to_owned(), url.to_owned()));
    }
}

/// A run's tunnel: the agent under its supervisor, and what is shared
/// of it.
pub struct RunTunnel {
    tunnel: Tunnel,
    view: Shared,
}

impl RunTunnel {
    /// Start the agent of a quick tunnel to the listener at `origin`,
    /// in the project's directory with this process's environment.
    pub async fn start(
        table: &muru_config::RunTunnel,
        project: &Path,
        origin: SocketAddr,
        grace: Duration,
        gate: Arc<Gate>,
        toolbar: bool,
    ) -> Result<Self, StartError> {
        let tunnel = Tunnel::start(Setting {
            command: table.command.clone(),
            args: table.args.clone(),
            origin: Origin::Quick {
                url: format!("http://{origin}"),
            },
            grace,
            cwd: project.to_path_buf(),
            env: std::env::vars().collect(),
            sink: None,
            identity: None,
            relay: None,
            log: std::path::PathBuf::new(),
            give_up_after: None,
            slot: 0,
        })
        .await?;

        let view = Arc::new(View {
            gate,
            provider: table.provider.unwrap_or_default(),
            toolbar,
            seen: Mutex::new(Seen {
                state: State::Starting,
                hostname: None,
                pid: None,
                restarts: 0,
            }),
        });

        let started = Self { tunnel, view };
        started.note();
        Ok(started)
    }

    /// What is shared of the tunnel.
    pub fn view(&self) -> Shared {
        Arc::clone(&self.view)
    }

    /// Take what the tunnel says of itself into what is shared.
    fn note(&self) {
        let status = self.tunnel.status();

        // Issue 1329: the gate is told the tunnel's name as it is now,
        // for the toolbar's Host check, and that it has none while down.

        self.view.gate.set_hostname(match status.state {
            State::Up => status.hostname.as_deref(),
            _ => None,
        });
        *self.view.seen.lock().expect("tunnel poisoned") = Seen {
            state: status.state,
            hostname: status.hostname,
            pid: status.pid,
            restarts: status.restarts,
        };
    }

    /// Wait for the tunnel to be up for the first time, and give its
    /// address.
    pub async fn wait_up(&mut self) -> Result<String, StartError> {
        let hostname = self
            .tunnel
            .wait_up(muru_controller::tunnel::READY_WITHIN)
            .await?;
        self.note();

        hostname
            .map(|hostname| format!("https://{hostname}"))
            .ok_or_else(|| StartError {
                reason: "the tunnel gave no address".to_owned(),
                lines: Vec::new(),
                no_token: false,
            })
    }

    /// Look at the tunnel, once a second, with what happened.
    pub async fn check(&mut self) -> Vec<Event> {
        let events = self.tunnel.check().await;
        self.note();
        events
    }

    /// The agent's last lines, for an exit's report.
    pub fn last_lines(&self) -> Vec<String> {
        self.tunnel.last_lines()
    }

    /// Stop the agent, killed when still there at `kill_at`.
    pub async fn stop(self, kill_at: tokio::time::Instant) {
        self.tunnel.stop(kill_at).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(table: &str, hostname: Option<&str>) -> View {
        let table: muru_config::RunTunnel = toml::from_str(table).unwrap();

        View {
            gate: gate(&table),
            provider: muru_config::TunnelProvider::Cloudflared,
            toolbar: false,
            seen: Mutex::new(Seen {
                state: match hostname {
                    Some(_) => State::Up,
                    None => State::Restarting,
                },
                hostname: hostname.map(str::to_owned),
                pid: Some(42),
                restarts: 1,
            }),
        }
    }

    #[test]
    fn a_tunnel_s_lines_give_its_address_who_reaches_it_and_an_entry_link() {
        let up = view(
            "open_paths = ['/webhooks/']",
            Some("calm-river.trycloudflare.com"),
        );
        let lines = up.lines();

        assert_eq!(
            lines[0],
            "tunnel https://calm-river.trycloudflare.com (cloudflared quick tunnel, open to \
             link holders and /webhooks/)"
        );
        assert!(
            lines[1].starts_with(
                "tunnel entry link, one use, valid 10m: \
                 https://calm-river.trycloudflare.com/_muru/tunnel/enter?token="
            ),
            "{}",
            lines[1]
        );
        assert_eq!(lines[2], "more entry links: muructl preview --print");
        assert_eq!(lines[3], SETTLING);

        // An open tunnel has no link to give unless the toolbar is on,
        // which a browser gets by entering, and one that is down no
        // lines at all.

        let mut open = view("access = 'open'", Some("calm-river.trycloudflare.com"));
        assert_eq!(
            open.lines(),
            [
                "tunnel https://calm-river.trycloudflare.com (cloudflared quick tunnel, open to \
              anyone who has the address)",
                SETTLING
            ]
        );

        open.toolbar = true;
        let lines = open.lines();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(
            lines[1].starts_with(
                "tunnel entry link for the toolbar, one use, valid 10m: \
                 https://calm-river.trycloudflare.com/_muru/tunnel/enter?token="
            ),
            "{lines:?}"
        );
        assert_eq!(lines[2], "more entry links: muructl preview --print");
        assert!(view("", None).lines().is_empty());
        assert_eq!(view("", None).link(LINK_VALID), None);
    }

    #[test]
    fn status_gives_the_address_and_state_and_never_a_link() {
        let status = view(
            "open_paths = ['/webhooks/']",
            Some("calm-river.trycloudflare.com"),
        )
        .status();

        assert_eq!(status.url, "https://calm-river.trycloudflare.com");
        assert_eq!(status.state, "up");
        assert_eq!(status.provider, "cloudflared");
        assert_eq!(status.access, "link");
        assert_eq!(status.open_paths, ["/webhooks/"]);
        assert_eq!((status.pid, status.restarts), (42, 1));
        assert!(!format!("{status:?}").contains("token"));

        let down = view("access = 'open'", None).status();
        assert_eq!((down.url.as_str(), down.state.as_str()), ("", "restarting"));
        assert_eq!(down.access, "open");
    }

    #[test]
    fn the_address_is_set_in_an_environment_once() {
        let mut env = vec![
            ("A".to_owned(), "1".to_owned()),
            (URL_VARIABLE.to_owned(), "https://old.example".to_owned()),
        ];
        set_env(&mut env, Some("https://new.example"));
        assert_eq!(
            env,
            [
                ("A".to_owned(), "1".to_owned()),
                (URL_VARIABLE.to_owned(), "https://new.example".to_owned())
            ]
        );
        set_env(&mut env, None);
        assert_eq!(env, [("A".to_owned(), "1".to_owned())]);
        assert_eq!(brief(Duration::from_secs(90)), "90s");
        assert_eq!(brief(Duration::from_secs(3600)), "1h");
    }
}
