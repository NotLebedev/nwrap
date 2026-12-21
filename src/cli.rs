//! Command-line surface.
//!
//! Parsing lives here so that `main` only has to deal with "success or exit
//! code". `clap` reports usage errors itself; we only pick the exit status:
//! help and version succeed, usage errors fail with 1 (the README documents
//! that 2 is reserved for a missing nix daemon).

use clap::Parser as _;

use crate::error::{Error, Result};

#[derive(Debug, clap::Parser)]
#[command(
    name = "nwrap",
    version,
    about = "Create an isolated environment for your agents with nix and bubblewrap",
    long_about = None
)]
pub struct Options {
    /// Bind mount HOST:CONTAINER[:ro|rw], or CONTAINER[:ro|rw] to mount that
    /// host path at the same path inside the sandbox; repeatable
    #[arg(short = 'm', long = "mount", value_name = "SPEC")]
    pub mounts: Vec<String>,

    /// Environment variable KEY=VALUE to set inside the sandbox; repeatable
    #[arg(short = 'e', long = "env", value_name = "KEY=VALUE")]
    pub env: Vec<String>,

    /// Config file to use instead of `$XDG_CONFIG_HOME/nwrap/config.toml`
    #[arg(long, value_name = "PATH")]
    pub config: Option<String>,

    /// Command to run inside the sandbox; everything after `--`
    #[arg(last = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Parse process arguments, turning `clap` failures into an [`Error`].
pub fn parse() -> Result<Options> {
    Options::try_parse().map_err(|error| {
        let code = u8::from(error.use_stderr());
        let _ = error.print();
        Error::silent(code)
    })
}
