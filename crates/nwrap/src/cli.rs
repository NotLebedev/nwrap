//! Command-line surface.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser as _;

#[derive(Debug, Default, clap::Parser)]
#[command(
    name = "nwrap",
    version,
    about = "Create an isolated environment for your agents with nix and bubblewrap",
    long_about = None
)]
pub struct Options {
    /// Allow the automatic read-write bind of an unlisted working directory for this run
    #[arg(long)]
    pub allow_untrusted_workspace: bool,
    /// Mount HOST:CONTAINER[:ro|rw|ro+w], or CONTAINER[:ro|rw|ro+w] in place;
    /// repeatable. ro+w gives a directory a temporary writable overlay
    #[arg(short = 'm', long = "mount", value_name = "SPEC")]
    pub mounts: Vec<String>,

    /// Set KEY=VALUE inside the sandbox; repeatable. Names reserved by nwrap are rejected
    #[arg(
        short = 'e',
        long = "env",
        value_name = "KEY=VALUE",
        value_parser = crate::config::parse_env_assignment
    )]
    pub env: Vec<(String, String)>,

    /// Enable rootless container runtimes (Podman) inside the sandbox
    #[arg(long, overrides_with = "no_containers")]
    pub containers: bool,

    /// Disable rootless container runtimes (Podman) inside the sandbox
    #[arg(long, overrides_with = "containers")]
    pub no_containers: bool,

    /// Config file to use instead of `$XDG_CONFIG_HOME/nwrap/config.json`
    #[arg(long, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Command to run inside the sandbox; everything after `--`
    #[arg(last = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Parse process arguments. On `--help`, `--version`, or usage errors, prints
/// clap's message and returns the exit code to terminate with (0 for help and
/// version, 1 for usage errors — 2 is reserved for host preflight failures).
pub fn parse() -> Result<Options, ExitCode> {
    Options::try_parse().map_err(|error| {
        let code = u8::from(error.use_stderr());
        let _ = error.print();
        ExitCode::from(code)
    })
}
