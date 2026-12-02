//! Launcher for the Podman/Nix sandbox: parses the CLI and the config files,
//! resolves them into a [`plan::Plan`], and (from the effects layer on) runs
//! podman with it.

mod cli;
mod config;
mod envs;
mod error;
mod mount;
mod paths;
mod plan;
#[cfg_attr(not(test), allow(dead_code, reason = "podman is wired up next"))]
mod podman;

use std::process::ExitCode;

use error::{Error, Result};
use paths::PathContext;
use plan::Plan;

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            error.report();
            error.exit_code()
        }
    }
}

fn run() -> Result<ExitCode> {
    let options = cli::parse()?;
    let paths = PathContext::from_env()?;
    let configs = config::load(options.config.as_deref(), options.no_config, &paths)?;
    let plan = Plan::resolve(&options, &configs, &paths)?;
    for notice in &plan.notices {
        eprintln!("{notice}");
    }

    Err(Error::new("sandbox execution is not implemented yet"))
}
