//! Environment variables handed to the sandbox.
//!
//! Config files carry a table, the command line carries `KEY=VALUE`, and both
//! end up as `(key, value)` pairs in the order `bwrap` should see them.

use crate::error::{Error, Result};

/// Variables the launcher owns. Letting a config override them would change how
/// the sandbox starts rather than what the payload sees.
const RESERVED: [&str; 5] = ["PATH", "HOME", "NWRAP_UID", "NWRAP_GID", "NWRAP_USER"];

/// Parse `KEY=VALUE` from `--env`. Everything after the first `=` is the value,
/// so values may contain `=` themselves.
pub fn parse_assignment(spec: &str) -> Result<(String, String)> {
    let Some((key, value)) = spec.split_once('=') else {
        return Err(Error::new(format!("--env expects KEY=VALUE, got ({spec})")));
    };
    if key.is_empty() {
        return Err(Error::new(format!("--env expects KEY=VALUE, got ({spec})")));
    }
    validate(key)?;
    Ok((key.to_string(), value.to_string()))
}

/// Reject names that are not portable environment variables, and the variables
/// the launcher sets itself.
pub fn validate(key: &str) -> Result<()> {
    let mut chars = key.chars();
    let well_formed = matches!(
        chars.next(),
        Some(first) if first.is_ascii_alphabetic() || first == '_'
    ) && chars
        .all(|character| character.is_ascii_alphanumeric() || character == '_');
    if !well_formed {
        return Err(Error::new(format!(
            "`{key}` is not a valid environment variable name"
        )));
    }
    if RESERVED.contains(&key) {
        return Err(Error::new(format!(
            "`{key}` is set by the launcher and cannot be overridden"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn splits_on_the_first_equals_sign() {
        assert_eq!(
            parse_assignment("URL=postgres://user:pass@host/db?a=b").ok(),
            Some((
                "URL".to_string(),
                "postgres://user:pass@host/db?a=b".to_string()
            ))
        );
    }

    #[test]
    fn empty_value_is_allowed() {
        assert_eq!(
            parse_assignment("EMPTY=").ok(),
            Some(("EMPTY".to_string(), String::new()))
        );
    }

    #[test]
    fn missing_equals_sign_is_rejected() {
        let error = parse_assignment("NOPE");
        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains("KEY=VALUE")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn empty_key_is_rejected() {
        assert!(parse_assignment("=value").is_err());
    }

    #[test]
    fn launcher_owned_names_are_rejected() {
        assert!(parse_assignment("PATH=/tmp").is_err());
        assert!(parse_assignment("HOME=/tmp").is_err());
        assert!(parse_assignment("NWRAP_UID=0").is_err());
    }

    #[test]
    fn names_must_be_portable() {
        assert!(parse_assignment("1BAD=1").is_err());
        assert!(parse_assignment("BAD-NAME=1").is_err());
        assert!(parse_assignment("GOOD_NAME=1").is_ok());
    }
}
