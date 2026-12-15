use std::collections::BTreeMap;

const MARK: &str = "[REDACTED]";

/// True for an environment variable whose value is treated as a credential: a name ending
/// in `TOKEN`, `KEY`, `SECRET` or `PASSWORD` (any case), or `DATABASE_URL`.
pub fn is_credential_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper == "DATABASE_URL"
        || ["TOKEN", "KEY", "SECRET", "PASSWORD"]
            .iter()
            .any(|suffix| upper.ends_with(suffix))
}

/// Replaces known credential values in text.
#[derive(Clone, Default)]
pub struct Redactor {
    /// The values to hide, longest first so a value that contains another is hidden whole.
    values: Vec<String>,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the values themselves.
        f.debug_struct("Redactor")
            .field("values", &self.values.len())
            .finish()
    }
}

impl Redactor {
    /// Hide credentials even when a JSON string escapes quotes or line breaks.
    pub fn redact_line(&self, text: &str) -> String {
        let plain = self.redact(text);
        if !text.contains('\\') {
            return plain;
        }
        fn scrub(r: &Redactor, v: &mut serde_json::Value) {
            match v {
                serde_json::Value::Object(o) => {
                    for (k, mut v) in std::mem::take(o) {
                        scrub(r, &mut v);
                        o.insert(r.redact(&k), v);
                    }
                }
                serde_json::Value::Array(a) => {
                    for i in a {
                        scrub(r, i)
                    }
                }
                serde_json::Value::String(t) => *t = r.redact(t),
                _ => {}
            }
        }
        let Ok(mut v) = serde_json::from_str::<serde_json::Value>(text) else {
            return plain;
        };
        let before = v.clone();
        scrub(self, &mut v);
        if before == v { plain } else { v.to_string() }
    }

    /// A redactor for these values. Empty values are ignored.
    pub fn new(values: impl IntoIterator<Item = String>) -> Self {
        let mut values: Vec<String> = values
            .into_iter()
            .filter(|value| !value.is_empty())
            .collect();
        values.sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
        values.dedup();
        Self { values }
    }

    /// A redactor for the credential-shaped variables of `env`, plus `extra` values.
    pub fn from_env(
        env: &BTreeMap<String, String>,
        extra: impl IntoIterator<Item = String>,
    ) -> Self {
        let from_env = env
            .iter()
            .filter(|(key, _)| is_credential_key(key))
            .map(|(_, value)| value.clone());
        Self::new(from_env.chain(extra))
    }

    /// `text` with every known value, and anything shaped like a GitHub installation token,
    /// replaced by `[REDACTED]`.
    pub fn redact(&self, text: &str) -> String {
        let mut result = text.to_owned();
        for value in &self.values {
            if result.contains(value.as_str()) {
                result = result.replace(value.as_str(), MARK);
            }
        }
        redact_installation_tokens(&result)
    }
}

/// `\bghs_[A-Za-z0-9]{20,}`: an installation token is short-lived and never in the
/// environment under a known name, so it is recognised by shape.
fn redact_installation_tokens(text: &str) -> String {
    const PREFIX: &str = "ghs_";
    if !text.contains(PREFIX) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut previous: Option<char> = None;
    while let Some(at) = rest.find(PREFIX) {
        let before = rest[..at]
            .chars()
            .next_back()
            .or(if at == 0 { previous } else { None });
        let at_boundary = !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let body = &rest[at + PREFIX.len()..];
        let body_len = body.chars().take_while(char::is_ascii_alphanumeric).count();
        out.push_str(&rest[..at]);
        if at_boundary && body_len >= 20 {
            out.push_str(MARK);
            previous = body[..body_len].chars().next_back();
            rest = &body[body_len..];
        } else {
            out.push_str(PREFIX);
            previous = Some('_');
            rest = body;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_keys_are_recognised_by_suffix() {
        for key in [
            "GH_TOKEN",
            "anthropic_api_key",
            "CLIENT_SECRET",
            "DB_PASSWORD",
            "DATABASE_URL",
        ] {
            assert!(is_credential_key(key), "{key}");
        }
        for key in ["PATH", "TOKEN_COUNT", "KEYBOARD", "HOME"] {
            assert!(!is_credential_key(key), "{key}");
        }
    }

    #[test]
    fn values_are_replaced_longest_first() {
        let redactor = Redactor::new(["abc".to_owned(), "abcdef".to_owned(), String::new()]);
        assert_eq!(
            redactor.redact("x abcdef y abc z"),
            "x [REDACTED] y [REDACTED] z"
        );
    }

    #[test]
    fn the_environment_names_what_to_hide() {
        let mut env = BTreeMap::new();
        env.insert("GH_TOKEN".to_owned(), "s3cr3t-value".to_owned());
        env.insert("HOME".to_owned(), "/home/agent".to_owned());
        let redactor = Redactor::from_env(&env, ["other-secret".to_owned()]);
        assert_eq!(
            redactor.redact("push with s3cr3t-value from /home/agent, other-secret"),
            "push with [REDACTED] from /home/agent, [REDACTED]"
        );
        assert!(!format!("{redactor:?}").contains("s3cr3t"));
    }

    #[test]
    fn installation_tokens_are_hidden_by_shape() {
        let token = format!("ghs_{}", "A1".repeat(12));
        let redactor = Redactor::default();
        assert_eq!(
            redactor.redact(&format!("auth {token}!")),
            "auth [REDACTED]!"
        );
        assert_eq!(
            redactor.redact("ghs_short and xghs_AAAAAAAAAAAAAAAAAAAAAAAA"),
            "ghs_short and xghs_AAAAAAAAAAAAAAAAAAAAAAAA"
        );
        assert_eq!(
            redactor.redact(&format!("{token} {token}")),
            "[REDACTED] [REDACTED]"
        );
    }
}
#[cfg(test)]
mod line_tests {
    use super::*;
    #[test]
    fn mixed_plain_and_json_escaped_values_are_both_hidden() {
        let redact = Redactor::new(["example-one".to_owned(), "example\ntwo".to_owned()]);
        let raw = r#"{"one":"example-one","two":"example\ntwo"}"#;
        assert_eq!(
            redact.redact_line(raw),
            r#"{"one":"[REDACTED]","two":"[REDACTED]"}"#
        );
    }
}
