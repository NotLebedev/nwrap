//! Command-line surface.
//!
//! Parsing lives here so that `main` only has to deal with "success or exit
//! code". `clap` reports usage errors itself; we only pick the exit status:
//! help and version succeed, usage errors fail with 1 (the README documents
//! that 2 is reserved for a missing nix daemon).

use crate::error::{Error, Result};

/// Options accepted by the launcher.
#[derive(Debug, clap::Parser)]
#[command(
    name = "podman-nix-dev",
    version,
    about = "Run commands in a Nix-enabled, disposable-home Podman sandbox",
    long_about = None
)]
pub struct Options {
    /// Bind mount HOST:CONTAINER[:ro|rw], or CONTAINER[:ro|rw] for an anonymous
    /// volume; repeatable
    #[arg(long = "mount", value_name = "SPEC")]
    pub mounts: Vec<String>,

    /// Environment variable KEY=VALUE to set inside the sandbox; repeatable
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub env: Vec<String>,

    /// Config file to use instead of the discovered ones
    #[arg(long, value_name = "PATH", conflicts_with = "no_config")]
    pub config: Option<String>,

    /// Ignore config files, including the project one
    #[arg(long)]
    pub no_config: bool,

    /// Command to run inside the sandbox; everything after `--`
    #[arg(last = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Parse process arguments, turning `clap` failures into an [`Error`].
pub fn parse() -> Result<Options> {
    <Options as clap::Parser>::try_parse().map_err(|error| {
        let code = u8::from(error.use_stderr());
        let _ = error.print();
        Error::silent(code)
    })
}
