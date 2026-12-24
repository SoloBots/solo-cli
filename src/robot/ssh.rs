//! A small SSH client for running commands and copying files to a robot or the HPC cluster.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use russh::client::{self, Handle};
use russh::keys::{
    PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate, known_hosts, load_secret_key,
};
use russh::{ChannelMsg, Disconnect};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How to log in.
#[derive(Clone)]
pub enum Auth {
    Password(String),
    Key {
        path: PathBuf,
        passphrase: Option<String>,
    },
    /// Every key held by the running SSH agent (`SSH_AUTH_SOCK`, or the OpenSSH agent pipe on Windows).
    Agent,
}

/// What to do with the server's host key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeys {
    /// Accept any key. Robots are reflashed often and get new host keys.
    AcceptAny,
    /// Check `~/.ssh/known_hosts` like OpenSSH: remember unknown hosts, refuse changed keys.
    KnownHosts,
}

/// Output of a command that ran on the robot.
#[derive(Debug)]
pub struct Output {
    pub status: u32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.status == 0
    }

    /// Turns a non-zero exit status into an error that includes stderr.
    pub fn check(self, what: &str) -> Result<Self> {
        if !self.success() {
            let detail = self.stderr.trim();
            let detail = if detail.is_empty() {
                self.stdout.trim()
            } else {
                detail
            };
            bail!("{what} failed (exit status {}): {detail}", self.status);
        }
        Ok(self)
    }
}

/// An open SSH connection.
pub struct Session {
    handle: Handle<HostKeyCheck>,
}

struct HostKeyCheck {
    policy: HostKeys,
    host: String,
    port: u16,
}

impl client::Handler for HostKeyCheck {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        if self.policy == HostKeys::AcceptAny {
            return Ok(true);
        }
        let key = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(cert) => {
                PublicKey::new(cert.public_key().clone(), "")
            }
        };
        Ok(check_known_host(&self.host, self.port, &key))
    }
}

/// Checks `key` against `~/.ssh/known_hosts` and records it if the host is new.
/// Anything that keeps the file from being read rejects the key, so a broken file can
/// never turn a pinned host into a "new" one.
fn check_known_host(host: &str, port: u16, key: &PublicKey) -> bool {
    let Some(path) = dirs::home_dir().map(|home| home.join(".ssh").join("known_hosts")) else {
        eprintln!("❌ Could not find your home folder to check the host key of {host}");
        return false;
    };
    if path.exists() {
        // russh treats an unopenable file like an empty one, so check readability first.
        if let Err(err) = std::fs::read(&path) {
            eprintln!("❌ Could not read {}: {err}", path.display());
            return false;
        }
    }
    match known_hosts::check_known_hosts_path(host, port, key, &path) {
        Ok(true) => true,
        Ok(false) => learn_host(host, port, key, &path),
        Err(russh::keys::Error::IO(_)) if !path.exists() => learn_host(host, port, key, &path),
        Err(russh::keys::Error::KeyChanged { line }) => {
            eprintln!(
                "❌ The host key of {host} does not match line {line} of {}.\n   \
                 If the server was really reinstalled, remove that line and try again.",
                path.display()
            );
            false
        }
        Err(err) => {
            eprintln!(
                "❌ Could not check the host key of {host} in {}: {err}",
                path.display()
            );
            false
        }
    }
}

/// Records the key of a new host. The key is only trusted once it is written down.
fn learn_host(host: &str, port: u16, key: &PublicKey, path: &std::path::Path) -> bool {
    let fingerprint = key.fingerprint(Default::default());
    match known_hosts::learn_known_hosts_path(host, port, key, path) {
        Ok(()) => {
            println!("🔑 Added {host} ({fingerprint}) to {}", path.display());
            true
        }
        Err(err) => {
            eprintln!(
                "❌ Could not record the host key of {host} ({fingerprint}) in {}: {err}",
                path.display()
            );
            false
        }
    }
}

impl Session {
    pub async fn connect(host: &str, port: u16, user: &str, auth: &Auth) -> Result<Self> {
        Self::connect_with(
            host,
            port,
            user,
            std::slice::from_ref(auth),
            HostKeys::AcceptAny,
        )
        .await
    }

    /// Connects and tries each way of logging in in turn until one is accepted.
    pub async fn connect_with(
        host: &str,
        port: u16,
        user: &str,
        auths: &[Auth],
        host_keys: HostKeys,
    ) -> Result<Self> {
        let config = Arc::new(client::Config {
            // Commands like `tail -F` or `uv sync` can be quiet for minutes, so dead
            // connections are detected with keepalives instead of an inactivity timeout.
            inactivity_timeout: None,
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 4,
            ..Default::default()
        });

        let mut handle = tokio::time::timeout(
            CONNECT_TIMEOUT,
            client::connect(
                config,
                (host, port),
                HostKeyCheck {
                    policy: host_keys,
                    host: host.to_owned(),
                    port,
                },
            ),
        )
        .await
        .with_context(|| format!("timed out connecting to {host}:{port}"))?
        .with_context(|| format!("could not connect to {host}:{port}"))?;

        for auth in auths {
            if authenticate(&mut handle, user, auth).await? {
                return Ok(Self { handle });
            }
        }
        bail!("authentication as `{user}` failed, check the username and password or key");
    }

    /// Runs `command` through the remote user's shell, optionally feeding `stdin`.
    pub async fn exec(&self, command: &str, stdin: Option<&[u8]>) -> Result<Output> {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let status = self
            .exec_streaming(command, stdin, &mut stdout, &mut stderr)
            .await?;
        Ok(Output {
            status,
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    }

    /// Runs `command` and writes its output to `stdout` and `stderr` as it arrives.
    /// Returns the exit status.
    pub async fn exec_streaming(
        &self,
        command: &str,
        stdin: Option<&[u8]>,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
    ) -> Result<u32> {
        let mut channel = self.handle.channel_open_session().await?;
        channel.exec(true, command).await?;
        if let Some(input) = stdin {
            channel.data(input).await?;
        }
        channel.eof().await?;

        let mut status = None;
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Data { data } => {
                    stdout.write_all(&data)?;
                    stdout.flush()?;
                }
                ChannelMsg::ExtendedData { data, ext: 1 } => {
                    stderr.write_all(&data)?;
                    stderr.flush()?;
                }
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                _ => {}
            }
        }
        status.context("the command ended without an exit status")
    }

    /// Writes `contents` to `remote_path`, which must be in a folder that exists.
    pub async fn write_file(&self, remote_path: &str, contents: &[u8]) -> Result<()> {
        self.exec(&format!("cat > {}", quote(remote_path)), Some(contents))
            .await?
            .check(&format!("writing {remote_path}"))?;
        Ok(())
    }

    /// Reads `remote_path` byte for byte (unlike [`exec`](Self::exec), which returns text).
    pub async fn read_file(&self, remote_path: &str) -> Result<Vec<u8>> {
        let mut contents = Vec::new();
        let mut stderr = Vec::new();
        let status = self
            .exec_streaming(
                &format!("cat {}", quote(remote_path)),
                None,
                &mut contents,
                &mut stderr,
            )
            .await?;
        if status != 0 {
            bail!(
                "reading {remote_path} failed (exit status {status}): {}",
                String::from_utf8_lossy(&stderr).trim()
            );
        }
        Ok(contents)
    }

    pub async fn close(self) -> Result<()> {
        self.handle
            .disconnect(Disconnect::ByApplication, "", "en")
            .await?;
        Ok(())
    }
}

/// Tries one way of logging in. `Ok(false)` means the server said no.
async fn authenticate(handle: &mut Handle<HostKeyCheck>, user: &str, auth: &Auth) -> Result<bool> {
    let result = match auth {
        Auth::Password(password) => handle.authenticate_password(user, password).await?,
        Auth::Key { path, passphrase } => {
            let key = load_secret_key(path, passphrase.as_deref())
                .with_context(|| format!("could not load SSH key {}", path.display()))?;
            let hash = handle.best_supported_rsa_hash().await?.flatten();
            handle
                .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await?
        }
        Auth::Agent => return authenticate_with_agent(handle, user).await,
    };
    Ok(result.success())
}

#[cfg(any(unix, windows))]
async fn authenticate_with_agent(handle: &mut Handle<HostKeyCheck>, user: &str) -> Result<bool> {
    use russh::keys::agent::client::AgentClient;

    #[cfg(unix)]
    let agent = AgentClient::connect_env().await;
    #[cfg(windows)]
    let agent = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await;

    // No agent running is not an error: the next way of logging in is tried.
    let Ok(mut agent) = agent else {
        return Ok(false);
    };
    let identities = agent.request_identities().await.unwrap_or_default();
    let hash = handle.best_supported_rsa_hash().await?.flatten();
    for identity in identities {
        let key = identity.public_key().into_owned();
        match handle
            .authenticate_publickey_with(user, key, hash, &mut agent)
            .await
        {
            Ok(result) if result.success() => return Ok(true),
            _ => continue,
        }
    }
    Ok(false)
}

#[cfg(not(any(unix, windows)))]
async fn authenticate_with_agent(_: &mut Handle<HostKeyCheck>, _: &str) -> Result<bool> {
    Ok(false)
}

/// Quotes `value` for a POSIX shell.
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_for_posix_shells() {
        assert_eq!(quote("/usr/bin/x"), "'/usr/bin/x'");
        assert_eq!(quote("it's"), r"'it'\''s'");
    }
}
