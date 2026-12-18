//! Talking to a robot: the manifests from solo-core and an SSH client.
//!
//! solo-core has two manifests, and each has its own module:
//!
//! - [`init_manifest`]: `config/init/init_manifest.toml`, the one-time robot setup
//!   that `solo robot init` and `solo robot check` copy.
//! - [`deploy_manifest`]: `robot/deploy.toml`, how `solo core build` builds solo-core
//!   and what `solo core deploy` copies after every build.
//!
//! Both list files the same way, with `[[files]]` entries. That shared part is in
//! [`files`].

pub mod deploy_manifest;
pub mod files;
pub mod init_manifest;
pub mod ssh;
