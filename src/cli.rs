//! Command-line surface.
//!
//! Parsing lives here so that `main` only has to deal with "success or exit
//! code". `clap` reports usage errors with exit code 2 and help/version with
//! exit code 0; this launcher normalises usage errors to 1 (see `README`).

use std::process::ExitCode;

/// Options accepted by the launcher.
#[derive(Debug, clap::Parser)]
#[command(
    name = "podman-nix-dev",
    version,
    about = "Run commands in a Nix-enabled, disposable-home Podman sandbox",
    long_about = None
)]
pub struct Options {
    /// Only used to keep the struct non-empty while the CLI is built out.
    #[arg(skip)]
    _placeholder: (),
}

/// Parse process arguments, turning `clap` failures into an exit code.
///
/// `clap` prints help and version to stdout and errors to stderr and reports
/// which via [`clap::Error::use_stderr`], so we only need to pick the code.
pub fn parse() -> Result<Options, ExitCode> {
    match <Options as clap::Parser>::try_parse() {
        Ok(options) => Ok(options),
        Err(error) => {
            let code = if error.use_stderr() {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            };
            let _ = error.print();
            Err(code)
        }
    }
}
