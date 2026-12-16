use std::collections::HashSet;
use std::fmt;

use super::message::extract_addresses;

/// Environment variable naming comma-separated allowed recipient addresses.
pub const ALLOW_RCPT_ENV: &str = "ROMACS_MAIL_ALLOW_RCPT";

/// Rejection returned when one or more recipients fall outside `ROMACS_MAIL_ALLOW_RCPT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub disallowed: Vec<String>,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "recipients refused by {ALLOW_RCPT_ENV}: {}",
            self.disallowed.join(", ")
        )
    }
}

impl std::error::Error for Refused {}

/// Pure recipient allowlist check (ruling 1).
///
/// - `env_value == None`: no restriction.
/// - `env_value == Some(csv)`: every recipient (after stripping display names /
///   angle brackets) must match an entry in `csv` case-insensitively.
///
/// # Errors
///
/// Returns `Err(Refused)` listing every recipient outside the allowlist.
pub fn allow_recipients(env_value: Option<&str>, recipients: &[String]) -> Result<(), Refused> {
    let Some(raw) = env_value else {
        return Ok(());
    };
    let allowed: HashSet<String> = raw
        .split(',')
        .map(normalize_address)
        .filter(|s| !s.is_empty())
        .collect();
    let mut disallowed = Vec::new();
    for rcpt in recipients {
        let parsed = extract_addresses(rcpt);
        if parsed.is_empty() {
            let norm = normalize_address(rcpt);
            if norm.is_empty() || !allowed.contains(&norm) {
                disallowed.push(rcpt.clone());
            }
            continue;
        }
        for addr in parsed {
            if !allowed.contains(&addr.to_ascii_lowercase()) {
                disallowed.push(addr);
            }
        }
    }
    if disallowed.is_empty() {
        Ok(())
    } else {
        Err(Refused { disallowed })
    }
}

fn normalize_address(raw: &str) -> String {
    let parsed = extract_addresses(raw);
    if let Some(first) = parsed.into_iter().next() {
        return first.to_ascii_lowercase();
    }
    raw.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim()
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_env_allows_all() {
        let rcpts = vec!["anyone@example.invalid".to_string()];
        assert_eq!(allow_recipients(None, &rcpts), Ok(()));
    }

    #[test]
    fn allowlist_is_case_insensitive_and_handles_display_names() {
        let env = "Alice@Example.Org, bob@example.net";
        let rcpts = vec![
            "Alice Smith <alice@example.org>".to_string(),
            "\"Bob, Jr.\" <BOB@EXAMPLE.NET>".to_string(),
        ];
        assert_eq!(allow_recipients(Some(env), &rcpts), Ok(()));
    }

    #[test]
    fn allowlist_refuses_disallowed_cc_or_bcc() {
        let env = "alice@example.org, bob@example.net";
        let rcpts = vec![
            "alice@example.org".to_string(),
            "Eve <eve@example.invalid>".to_string(),
        ];
        let err = allow_recipients(Some(env), &rcpts).unwrap_err();
        assert_eq!(err.disallowed, vec!["eve@example.invalid".to_string()]);
    }

    #[test]
    fn empty_allowlist_refuses_everything() {
        let rcpts = vec!["alice@example.org".to_string()];
        let err = allow_recipients(Some(""), &rcpts).unwrap_err();
        assert_eq!(err.disallowed, vec!["alice@example.org".to_string()]);
    }
}
