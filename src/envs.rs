//! Environment variables handed to the container.
//!
//! Config files carry a table, the command line carries `KEY=VALUE`, and both
//! end up as `(key, value)` pairs in the order podman should see them.

use std::collections::BTreeMap;

use crate::error::{Error, Result};

/// Parse `KEY=VALUE` from `--env`. Everything after the first `=` is the value,
/// so values may contain `=` themselves.
pub fn parse_assignment(spec: &str) -> Result<(String, String)> {
    let Some((key, value)) = spec.split_once('=') else {
        return Err(Error::new(format!("--env expects KEY=VALUE, got ({spec})")));
    };
    if key.is_empty() {
        return Err(Error::new(format!("--env expects KEY=VALUE, got ({spec})")));
    }
    Ok((key.to_string(), value.to_string()))
}

/// Config tables are already keyed, so no parsing is needed; a `BTreeMap` also
/// gives a stable order across runs.
pub fn from_config(env: &BTreeMap<String, String>) -> Vec<(String, String)> {
    env.iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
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
    fn config_entries_keep_a_stable_order() {
        let mut env = BTreeMap::new();
        env.insert("B".to_string(), "2".to_string());
        env.insert("A".to_string(), "1".to_string());
        assert_eq!(
            from_config(&env),
            vec![
                ("A".to_string(), "1".to_string()),
                ("B".to_string(), "2".to_string()),
            ]
        );
    }
}
