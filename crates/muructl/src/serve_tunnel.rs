//! `muructl serve`'s tunnel (design specification section 13.18, ADR
//! 0143, issue 481): a named Cloudflare Tunnel whose agent runs beside
//! the application in its container, each replica its own on the same
//! token.
//!
//! The serve file's `[serve.tunnel]` table asks for it. Serve makes a
//! Unix socket for the agent's requests in its run directory, which its
//! edge serves as the listener `cloudflared`, and starts the agent once the
//! application is otherwise ready, so the tunnel takes no request the
//! edge cannot answer. A tunnel that is required holds `/readyz` until
//! it is up and ends the process when its agent keeps exiting, as a
//! required service does. At a stop the agent goes first.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use muru_controller::tunnel::{
    Event, Origin, Setting, StartError, State, Token, TokenSource, Tunnel,
};
use muru_proto::admin::v1 as pb;

/// The file of the tunnel's socket, in `t` of the run directory: the
/// tunnel's name, as a daemon's tunnel listener's is.
const SOCKET: &str = "cloudflared.sock";

/// The mode of the tunnel's socket and of its directory: the user serve
/// runs as, which the agent runs as too, and no one else.
const SOCKET_MODE: u32 = 0o600;

/// Quick exits in a row after which a required tunnel's agent is given
/// up on and the process ends.
const GIVE_UP_AFTER: u32 = 5;

/// The tunnel a serve file asks for, before anything of it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    /// The table.
    pub table: muru_config::ServeTunnel,
    /// The directory of the file the table is in, which a token's
    /// relative file is taken from.
    pub directory: PathBuf,
    /// The table as an error names it, with its file.
    pub from: String,
    /// The socket the agent's requests arrive on.
    pub socket: PathBuf,
}

/// What status shows of the tunnel, shared with the admin socket.
pub type Shared = Arc<Mutex<pb::TunnelBrief>>;

impl Planned {
    /// The tunnel of the uppermost serve file that has one, with its
    /// socket in the run directory. `files` are the serve files, each
    /// over the one before it.
    pub fn of(
        files: &[(PathBuf, muru_config::ServeFile)],
        run_dir: &Path,
    ) -> anyhow::Result<Option<Self>> {
        let Some((path, table)) = files
            .iter()
            .rev()
            .find_map(|(path, file)| Some((path, file.serve.tunnel.clone()?)))
        else {
            return Ok(None);
        };

        let from = format!("[serve.tunnel] in {}", path.display());
        let run_dir = std::path::absolute(run_dir).unwrap_or_else(|_| run_dir.to_path_buf());
        let socket = run_dir.join(muru_config::listen::TUNNELS_DIR).join(SOCKET);

        muru_config::listen::check_path_length(&socket).map_err(|error| {
            anyhow::anyhow!("{from}: {error}; give a shorter run directory with --run-dir")
        })?;

        Ok(Some(Self {
            table,
            directory: path
                .parent()
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
            from,
            socket,
        }))
    }

    /// The tunnel's token, from the variable or the file the table
    /// binds it to. The error names the binding and never a value.
    pub fn token(&self) -> Result<Token, String> {
        let binding = &self.table.token;

        let text = match (&binding.env, &binding.file) {
            (Some(variable), _) => std::env::var(variable).map_err(|_| {
                format!(
                    "{}: the variable {variable}, which the token is bound to, is not set",
                    self.from
                )
            })?,
            (None, Some(file)) => {
                let path = self.directory.join(file);

                std::fs::read_to_string(&path).map_err(|error| {
                    format!(
                        "{}: the file {}, which the token is bound to, could not be read: \
                         {error}",
                        self.from,
                        path.display()
                    )
                })?
            }
            (None, None) => return Err(format!("{}: the token is bound to nothing", self.from)),
        };

        Token::new(&text).map_err(|error| format!("{}: {error}", self.from))
    }

    /// Check, before anything starts, that the agent's program is there
    /// and the token can be read, so that a container whose tunnel
    /// cannot run says so at its start.
    pub fn check(&self, project: &Path) -> anyhow::Result<()> {
        muru_controller::tunnel::find(
            self.table.command.as_deref(),
            project,
            std::env::var_os("PATH").as_deref(),
        )
        .map_err(|error| anyhow::anyhow!("{}: {error}", self.from))?;
        self.token().map_err(anyhow::Error::msg)?;
        Ok(())
    }

    /// Make the tunnels' directory in the run directory and bind the
    /// socket in it, for this user alone.
    pub fn bind(&self) -> anyhow::Result<std::os::unix::net::UnixListener> {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = self.socket.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(directory)
            .with_context(|| format!("creating {}", directory.display()))?;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("setting the mode of {}", directory.display()))?;

        let file = muru_controller::listen::SocketFile {
            mode: SOCKET_MODE,
            ..muru_controller::listen::SocketFile::at(self.socket.clone())
        };

        muru_controller::listen::bind(&file, None).map_err(|error| {
            anyhow::anyhow!(
                "{}: cannot listen on unix:{}: {error}",
                self.from,
                self.socket.display()
            )
        })
    }

    /// Remove the socket and its directory, as serve stops.
    pub fn remove(&self) {
        muru_controller::listen::remove(&self.socket);

        if let Some(directory) = self.socket.parent() {
            let _ = std::fs::remove_dir(directory);
        }
    }
}

/// A serve's tunnel: what was asked for, and its agent once started.
pub struct ServeTunnel {
    planned: Planned,
    project: PathBuf,
    grace: Duration,
    tunnel: Option<Tunnel>,
    shared: Shared,
    /// Why the agent could not be started, as last said.
    refusal: Option<String>,
}

impl ServeTunnel {
    /// A tunnel whose agent is not started yet: it waits for the
    /// application. The agent will run in `project` and be told to give
    /// its requests in flight `grace` when it is stopped.
    pub fn new(planned: Planned, project: &Path, grace: Duration) -> Self {
        let shared = Arc::new(Mutex::new(pb::TunnelBrief {
            name: muru_config::TUNNEL_NAME.to_owned(),
            socket: format!("unix:{}", planned.socket.display()),
            state: "waiting".to_owned(),
            provider: planned
                .table
                .provider
                .unwrap_or_default()
                .as_str()
                .to_owned(),
            pid: 0,
            restarts: 0,
            detail: String::new(),
        }));

        Self {
            planned,
            project: project.to_path_buf(),
            grace,
            tunnel: None,
            shared,
            refusal: None,
        }
    }

    /// What status shows of the tunnel.
    pub fn shared(&self) -> Shared {
        Arc::clone(&self.shared)
    }

    /// Whether the container needs the tunnel.
    pub fn required(&self) -> bool {
        self.planned.table.required()
    }

    /// Whether the agent has been started.
    pub fn started(&self) -> bool {
        self.tunnel.is_some()
    }

    /// Whether the tunnel is up.
    pub fn up(&self) -> bool {
        self.state() == Some(State::Up)
    }

    /// Whether the agent kept exiting and was given up on.
    pub fn failed(&self) -> bool {
        self.state() == Some(State::Failed)
    }

    fn state(&self) -> Option<State> {
        self.tunnel.as_ref().map(|tunnel| tunnel.status().state)
    }

    /// Take what the tunnel says of itself into what is shared.
    fn note(&self) {
        let mut shared = self.shared.lock().expect("tunnel poisoned");

        match &self.tunnel {
            Some(tunnel) => {
                let status = tunnel.status();
                shared.state = status.state.as_str().to_owned();
                shared.pid = status.pid.unwrap_or(0);
                shared.restarts = status.restarts;
                shared.detail = status.failure.unwrap_or_default();
            }
            None => {
                shared.detail = self.refusal.clone().unwrap_or_default();

                if self.refusal.is_some() {
                    shared.state = "failed".to_owned();
                }
            }
        }
    }

    /// Start the agent in the project's directory with this process's
    /// environment. Its token is asked of its binding at every start of
    /// the agent, this one and each after an exit, so a file that was
    /// replaced is read again then. Whether it was started; a refusal
    /// is given once for as long as it stays the same.
    pub async fn start(&mut self) -> Result<(), Option<String>> {
        let planned = self.planned.clone();
        let token = TokenSource::new(move || std::future::ready(planned.token()));

        let started = Tunnel::start(Setting {
            command: self.planned.table.command.clone(),
            args: self.planned.table.args.clone(),
            origin: Origin::Token(token),
            grace: self.grace,
            cwd: self.project.clone(),
            env: std::env::vars().collect(),
            sink: None,
            identity: None,
            relay: None,
            log: PathBuf::new(),
            give_up_after: self.required().then_some(GIVE_UP_AFTER),
            slot: 0,
        })
        .await
        .map_err(|error: StartError| error.to_string());

        let outcome = match started {
            Ok(tunnel) => {
                self.tunnel = Some(tunnel);
                self.refusal = None;
                Ok(())
            }
            Err(error) => {
                let news = (self.refusal.as_ref() != Some(&error)).then(|| error.clone());
                self.refusal = Some(error);
                Err(news)
            }
        };

        self.note();
        outcome
    }

    /// Look at the tunnel, once a second, with what happened.
    pub async fn check(&mut self) -> Vec<Event> {
        let events = match &mut self.tunnel {
            Some(tunnel) => tunnel.check().await,
            None => Vec::new(),
        };

        self.note();
        events
    }

    /// The agent's last lines, for an exit's report.
    pub fn last_lines(&self) -> Vec<String> {
        self.tunnel
            .as_ref()
            .map(Tunnel::last_lines)
            .unwrap_or_default()
    }

    /// Stop the agent and wait for it, killed when still there at
    /// `kill_at`. Whether there was an agent to stop.
    pub async fn stop(self, kill_at: tokio::time::Instant) -> bool {
        self.shared.lock().expect("tunnel poisoned").state = "stopping".to_owned();

        match self.tunnel {
            Some(tunnel) => {
                tunnel.stop(kill_at).await;
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(text: &str) -> Vec<(PathBuf, muru_config::ServeFile)> {
        vec![(
            PathBuf::from("/etc/muru/serve.toml"),
            muru_config::parse_serve_file(text).unwrap(),
        )]
    }

    #[test]
    fn a_serve_file_s_tunnel_has_its_socket_in_the_run_directory() {
        assert_eq!(
            Planned::of(&files("[serve]\nprocesses = 2\n"), Path::new("/run/muru")).unwrap(),
            None
        );

        let planned = Planned::of(
            &files("[serve.tunnel]\ntoken = { file = 'token' }\nrequired = false\n"),
            Path::new("/run/muru"),
        )
        .unwrap()
        .unwrap();

        assert_eq!(planned.socket, Path::new("/run/muru/t/cloudflared.sock"));
        assert_eq!(planned.directory, Path::new("/etc/muru"));
        assert_eq!(planned.from, "[serve.tunnel] in /etc/muru/serve.toml");
        assert!(!planned.table.required());

        // A token that cannot be read is said by its binding.

        let error = planned.token().unwrap_err();
        assert!(
            error.starts_with(
                "[serve.tunnel] in /etc/muru/serve.toml: the file /etc/muru/token, which the \
                 token is bound to, could not be read"
            ),
            "{error}"
        );

        // A run directory too deep for the socket is refused.

        let deep = PathBuf::from(format!("/{}", "d".repeat(120)));
        let error = Planned::of(&files("[serve.tunnel]\ntoken = { env = 'T' }\n"), &deep)
            .unwrap_err()
            .to_string();
        assert!(error.contains("bytes long"), "{error}");
    }
}
