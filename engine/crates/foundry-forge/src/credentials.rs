use std::fmt;

/// The environment variables a token is read from, in order: the first non-empty one wins.
pub const TOKEN_ENV: [&str; 2] = ["GH_TOKEN", "GITHUB_TOKEN"];

/// A token. Its text is reachable only inside this crate, and it never prints.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wrap a token read from the environment.
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    /// The token, for the one place that writes it into an `authorization` header.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// A snapshot of the token variables, taken once where the process environment is read. The
/// direct transport holds one; nothing else in the engine needs to know where a token lives.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CredentialEnv {
    /// One entry per name of [`TOKEN_ENV`]: `None` when unset, `Some` when set, even to empty.
    values: [Option<Secret>; 2],
}

impl fmt::Debug for CredentialEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut map = f.debug_map();
        for (name, value) in TOKEN_ENV.iter().zip(&self.values) {
            map.entry(
                name,
                &match value {
                    None => "<unset>",
                    Some(secret) if secret.expose().is_empty() => "<empty>",
                    Some(_) => "<set>",
                },
            );
        }
        map.finish()
    }
}

impl CredentialEnv {
    /// Read the token variables from this process's environment.
    pub fn from_process() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Read the token variables through `lookup`, for a caller that holds its own environment
    /// map (a step's environment, a test).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            values: TOKEN_ENV.map(|name| lookup(name).map(Secret::new)),
        }
    }

    /// An environment with no token variable set.
    pub fn none() -> Self {
        Self::default()
    }

    /// An environment where only `name` is set. `name` must be one of [`TOKEN_ENV`]; any other
    /// name leaves the environment empty.
    pub fn with(name: &str, token: impl Into<String>) -> Self {
        let token = token.into();
        Self::from_lookup(|candidate| (candidate == name).then(|| token.clone()))
    }

    /// The token to use, or why there is none.
    pub(crate) fn select(&self) -> Credential {
        for (name, value) in TOKEN_ENV.iter().zip(&self.values) {
            if let Some(secret) = value
                && !secret.expose().is_empty()
            {
                return Credential::Selected {
                    token: secret.clone(),
                    source: name,
                };
            }
        }
        let names = TOKEN_ENV.join(" or ");
        // A variable set to nothing is how a run is denied a credential on purpose, so it is
        // told apart from one that was never set.
        if self.values.iter().any(Option::is_some) {
            return Credential::Missing(format!("credential environment {names} is empty"));
        }
        Credential::Missing(format!("credential environment {names} is not set"))
    }

    /// The name of the variable the token is read from, when there is one.
    pub fn source(&self) -> Option<&'static str> {
        match self.select() {
            Credential::Selected { source, .. } => Some(source),
            Credential::Missing(_) => None,
        }
    }
}

/// The outcome of looking for a token.
#[derive(Debug, Clone)]
pub(crate) enum Credential {
    /// A token, and the name of the variable it came from. The name is safe to report.
    Selected {
        /// The token.
        token: Secret,
        /// `GH_TOKEN` or `GITHUB_TOKEN`.
        source: &'static str,
    },
    /// No token, with the operator's message.
    Missing(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(gh: Option<&str>, github: Option<&str>) -> CredentialEnv {
        CredentialEnv::from_lookup(|name| match name {
            "GH_TOKEN" => gh.map(str::to_owned),
            "GITHUB_TOKEN" => github.map(str::to_owned),
            _ => None,
        })
    }

    fn selected(env: &CredentialEnv) -> Option<(&'static str, String)> {
        match env.select() {
            Credential::Selected { token, source } => Some((source, token.expose().to_owned())),
            Credential::Missing(_) => None,
        }
    }

    fn missing(env: &CredentialEnv) -> Option<String> {
        match env.select() {
            Credential::Selected { .. } => None,
            Credential::Missing(message) => Some(message),
        }
    }

    #[test]
    fn gh_token_wins_over_github_token() {
        assert_eq!(
            selected(&env(Some("a"), Some("b"))),
            Some(("GH_TOKEN", "a".to_owned()))
        );
        assert_eq!(
            selected(&env(None, Some("b"))),
            Some(("GITHUB_TOKEN", "b".to_owned()))
        );
        // An empty first variable does not hide a set second one.
        assert_eq!(
            selected(&env(Some(""), Some("b"))),
            Some(("GITHUB_TOKEN", "b".to_owned()))
        );
    }

    #[test]
    fn an_empty_variable_is_told_apart_from_an_unset_one() {
        assert_eq!(
            missing(&env(Some(""), None)).as_deref(),
            Some("credential environment GH_TOKEN or GITHUB_TOKEN is empty")
        );
        assert_eq!(
            missing(&env(None, None)).as_deref(),
            Some("credential environment GH_TOKEN or GITHUB_TOKEN is not set")
        );
    }

    #[test]
    fn a_token_never_prints() {
        let env = env(Some("ghp_secret_value"), None);
        let printed = format!("{env:?} {:?}", Secret::new("ghp_secret_value"));
        assert!(!printed.contains("ghp_secret_value"), "{printed}");
        assert!(printed.contains("<set>"));
    }
}
