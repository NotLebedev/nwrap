//! Launcher errors.
//!
//! Every failure carries the exit status the process should end with, so the
//! top level can report once and leave. Subprocess output is never wrapped into
//! an error message: children write to the inherited streams themselves, which
//! keeps their formatting intact and is why [`Error::silent`] exists.

use std::fmt;
use std::process::ExitCode;

/// Exit status for generic failures: bad usage, config, mounts, I/O, spawn.
pub const FAILURE: u8 = 1;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub struct Error {
    message: Option<String>,
    exit: u8,
}

impl Error {
    /// Failure with the default exit status; `message` is printed as
    /// `error: <message>`.
    pub fn new(message: impl Into<String>) -> Self {
        Self::with_code(message, FAILURE)
    }

    /// Failure that already knows which status it must end with, for example
    /// the status of a child process.
    pub fn with_code(message: impl Into<String>, exit: u8) -> Self {
        Self {
            message: Some(message.into()),
            exit,
        }
    }

    /// No message of our own: whatever wrote to the streams already said it.
    pub fn silent(exit: u8) -> Self {
        Self {
            message: None,
            exit,
        }
    }

    pub fn from_io(context: &str, error: &std::io::Error) -> Self {
        Self::new(format!("{context}: {error}"))
    }

    pub fn report(&self) {
        if let Some(message) = &self.message {
            eprintln!("error: {message}");
        }
    }

    pub fn exit_code(&self) -> ExitCode {
        ExitCode::from(self.exit)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.message {
            Some(message) => f.write_str(message),
            None => write!(f, "failed with exit status {}", self.exit),
        }
    }
}

impl std::error::Error for Error {}
