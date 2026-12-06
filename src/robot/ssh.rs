//! A small SSH client for running commands and copying files to a robot.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use russh::client::{self, Handle};
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use russh::{ChannelMsg, Disconnect};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How to log in to the robot.
#[derive(Clone)]
pub enum Auth {
    Password(String),
    Key {
        path: PathBuf,
        passphrase: Option<String>,
    },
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

/// An open SSH connection to a robot.
pub struct Session {
    handle: Handle<AcceptAnyHostKey>,
}

/// Robots are reflashed often and get new host keys, so every key is accepted,
/// like the earlier Python tool did.
struct AcceptAnyHostKey;

impl client::Handler for AcceptAnyHostKey {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

impl Session {
    pub async fn connect(host: &str, port: u16, user: &str, auth: &Auth) -> Result<Self> {
        let config = Arc::new(client::Config {
            inactivity_timeout: Some(Duration::from_secs(60)),
            ..Default::default()
        });

        let mut handle = tokio::time::timeout(
            CONNECT_TIMEOUT,
            client::connect(config, (host, port), AcceptAnyHostKey),
        )
        .await
        .with_context(|| format!("timed out connecting to {host}:{port}"))?
        .with_context(|| format!("could not connect to {host}:{port}"))?;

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
        };
        if !result.success() {
            bail!("authentication as `{user}` failed, check the username and password or key");
        }
        Ok(Self { handle })
    }

    /// Runs `command` through the remote user's shell, optionally feeding `stdin`.
    pub async fn exec(&self, command: &str, stdin: Option<&[u8]>) -> Result<Output> {
        let mut channel = self.handle.channel_open_session().await?;
        channel.exec(true, command).await?;
        if let Some(input) = stdin {
            channel.data(input).await?;
        }
        channel.eof().await?;

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut status = None;
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
                ChannelMsg::ExtendedData { data, ext: 1 } => stderr.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                _ => {}
            }
        }
        Ok(Output {
            status: status.context("the command ended without an exit status")?,
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    }

    /// Writes `contents` to `remote_path`, which must be in a folder that exists.
    pub async fn write_file(&self, remote_path: &str, contents: &[u8]) -> Result<()> {
        self.exec(&format!("cat > {}", quote(remote_path)), Some(contents))
            .await?
            .check(&format!("writing {remote_path}"))?;
        Ok(())
    }

    pub async fn close(self) -> Result<()> {
        self.handle
            .disconnect(Disconnect::ByApplication, "", "en")
            .await?;
        Ok(())
    }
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
