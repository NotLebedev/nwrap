//! `nwrap`: run commands in a Nix-enabled, disposable-home bubblewrap sandbox.

#![allow(clippy::missing_errors_doc)]

pub mod bwrap;
pub mod cli;
pub mod config;
pub mod containers;
pub mod mount;
pub mod signal;
pub mod userns;
pub mod validate_host;
