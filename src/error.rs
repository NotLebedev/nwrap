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

    #[cfg(test)]
    pub fn code(&self) -> u8 {
        self.exit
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

/// Status a child process implies for us: its exit code, or `128 + signal`
/// when it was killed (the shell convention the README documents).
pub fn status_code(status: std::process::ExitStatus) -> u8 {
    use std::os::unix::process::ExitStatusExt;

    if let Some(code) = status.code() {
        return u8::try_from(code).unwrap_or(FAILURE);
    }
    status
        .signal()
        .and_then(|signal| u8::try_from(signal).ok())
        .map_or(FAILURE, |signal| 128_u8.saturating_add(signal))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn exit_codes_pass_through() {
        assert_eq!(status_code(std::process::ExitStatus::from_raw(3 << 8)), 3);
    }

    #[test]
    fn signals_become_128_plus_the_signal() {
        assert_eq!(status_code(std::process::ExitStatus::from_raw(9)), 137);
        assert_eq!(status_code(std::process::ExitStatus::from_raw(2)), 130);
    }

    #[test]
    fn silent_errors_print_nothing_but_keep_the_status() {
        let error = Error::silent(130);
        assert_eq!(error.code(), 130);
        assert_eq!(error.to_string(), "failed with exit status 130");
    }
}
