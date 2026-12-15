use std::fmt;

/// The variables the token is read from, in order: the first non-empty one wins. They are the
/// names the original adapter reads for `github.com`
/// (the workflow contract).
pub const GITHUB_TOKEN_ENV: [&str; 2] = ["GH_TOKEN", "GITHUB_TOKEN"];

/// The user name GitHub expects beside a token used as a password.
const GITHUB_TOKEN_USER: &str = "x-access-token";

/// A secret. Its text is reachable only inside this crate and it never prints.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wrap a secret read from the environment.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The secret, for the one place that puts it in the environment of a `git` process.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// A user name and secret for one HTTPS origin.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    origin: String,
    username: String,
    password: Secret,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("origin", &self.origin)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl Credentials {
    /// A GitHub token, offered to `https://github.com` and to nothing else.
    pub fn github_token(token: impl Into<String>) -> Self {
        Self {
            origin: "https://github.com".to_owned(),
            username: GITHUB_TOKEN_USER.to_owned(),
            password: Secret::new(token),
        }
    }

    /// Credentials for another HTTPS origin (`https://host` or `https://host:port`). `None`
    /// when `origin` is not one: a secret is never sent over plain HTTP.
    pub fn for_origin(
        origin: &str,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Option<Self> {
        let url = HttpUrl::parse(origin)?;
        if !url.secure || url.userinfo || !matches!(url.path.as_str(), "" | "/") {
            return None;
        }
        Some(Self {
            origin: url.origin(),
            username: username.into(),
            password: Secret::new(password),
        })
    }

    /// The GitHub token of this process's environment, under [`GITHUB_TOKEN_ENV`].
    pub fn github_from_env() -> Option<Self> {
        Self::github_from_lookup(|name| std::env::var(name).ok())
    }

    /// The GitHub token read through `lookup`, for a caller that holds its own environment map.
    pub fn github_from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Option<Self> {
        GITHUB_TOKEN_ENV
            .iter()
            .filter_map(|name| lookup(name))
            .find(|value| !value.is_empty())
            .map(Self::github_token)
    }

    /// The origin these credentials are for, as `https://host[:port]`.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub(crate) fn username(&self) -> &str {
        &self.username
    }

    pub(crate) fn password(&self) -> &Secret {
        &self.password
    }

    /// Whether `url` is an HTTPS URL on this origin. Anything else gets no credentials.
    pub(crate) fn applies_to(&self, url: &str) -> bool {
        HttpUrl::parse(url).is_some_and(|parsed| parsed.secure && parsed.origin() == self.origin)
    }

    /// `text` with the secret replaced, should `git` ever echo it.
    pub(crate) fn redact(&self, text: &str) -> String {
        let secret = self.password.expose();
        if secret.is_empty() {
            text.to_owned()
        } else {
            text.replace(secret, "***")
        }
    }
}

/// The credentials among `all` that apply to `url`, if any.
pub(crate) fn select<'a>(all: &'a [Credentials], url: &str) -> Option<&'a Credentials> {
    all.iter().find(|credentials| credentials.applies_to(url))
}

/// What this crate needs to know about an `http://` or `https://` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HttpUrl {
    /// `https`, as opposed to `http`.
    pub secure: bool,
    /// The host, lower-cased; an IPv6 literal keeps its brackets.
    pub host: String,
    /// The port, when one is written and is not the scheme's default.
    pub port: Option<u16>,
    /// A user or password is embedded before the host.
    pub userinfo: bool,
    /// Everything from the first `/` up to a query or fragment.
    pub path: String,
    /// A `?` or `#` part is present.
    pub extra: bool,
}

impl HttpUrl {
    /// Read `url`; `None` when it is not a well-formed HTTP(S) URL.
    pub(crate) fn parse(url: &str) -> Option<Self> {
        let (secure, rest) = if let Some(rest) = strip_prefix_ignore_case(url, "https://") {
            (true, rest)
        } else {
            (false, strip_prefix_ignore_case(url, "http://")?)
        };
        if rest.contains('\\') || rest.chars().any(char::is_whitespace) {
            return None;
        }
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(authority_end);
        let (userinfo, host_port) = match authority.rfind('@') {
            Some(at) => (true, &authority[at + 1..]),
            None => (false, authority),
        };
        let (host, port) = split_port(host_port)?;
        if host.is_empty() {
            return None;
        }
        let default_port = if secure { 443 } else { 80 };
        let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
        Some(Self {
            secure,
            host: host.to_ascii_lowercase(),
            port: port.filter(|port| *port != default_port),
            userinfo,
            path: tail[..path_end].to_owned(),
            extra: path_end < tail.len(),
        })
    }

    /// `scheme://host[:port]`, with a default port left out, as a browser's `origin`.
    pub(crate) fn origin(&self) -> String {
        let scheme = if self.secure { "https" } else { "http" };
        match self.port {
            Some(port) => format!("{scheme}://{}:{port}", self.host),
            None => format!("{scheme}://{}", self.host),
        }
    }
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// Split `host[:port]`; an IPv6 literal is `[...]` and may hold colons of its own.
fn split_port(host_port: &str) -> Option<(&str, Option<u16>)> {
    let colon = if host_port.starts_with('[') {
        let close = host_port.find(']')?;
        match &host_port[close + 1..] {
            "" => None,
            after if after.starts_with(':') => Some(close + 1),
            _ => return None,
        }
    } else {
        host_port.rfind(':')
    };
    match colon {
        None => Some((host_port, None)),
        Some(at) => {
            let port = &host_port[at + 1..];
            if port.is_empty() {
                return Some((&host_port[..at], None));
            }
            Some((&host_port[..at], Some(port.parse().ok()?)))
        }
    }
}

/// Hide the user part of every URL in `text`: a remote configured with embedded credentials
/// must not surface them through an error message or a stored record.
pub(crate) fn scrub_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (before, after) = rest.split_at(at + 3);
        out.push_str(before);
        let end = after
            .find(|c: char| c == '/' || c == '\'' || c == '"' || c.is_whitespace())
            .unwrap_or(after.len());
        let authority = &after[..end];
        match authority.rfind('@') {
            Some(user_end) => {
                out.push_str("***@");
                out.push_str(&authority[user_end + 1..]);
            }
            None => out.push_str(authority),
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_offered_to_its_https_origin_only() {
        let token = Credentials::github_token("not-a-real-token");
        assert!(token.applies_to("https://github.com/acme/widgets.git"));
        assert!(token.applies_to("HTTPS://GitHub.com:443/acme/widgets"));
        assert!(!token.applies_to("http://github.com/acme/widgets.git"));
        assert!(!token.applies_to("https://github.com.example.test/acme/widgets.git"));
        assert!(!token.applies_to("https://github.com:8443/acme/widgets.git"));
        assert!(!token.applies_to("git@github.com:acme/widgets.git"));
        assert!(!token.applies_to("file:///srv/git/acme/widgets.git"));
    }

    #[test]
    fn a_secret_never_prints() {
        let token = Credentials::github_token("not-a-real-token");
        let shown = format!("{token:?} {:?}", token.password());
        assert!(!shown.contains("not-a-real-token"), "{shown}");
        assert_eq!(
            token.redact("fatal: bad not-a-real-token here"),
            "fatal: bad *** here"
        );
    }

    #[test]
    fn the_first_non_empty_variable_is_the_token() {
        let read = |gh: Option<&str>, github: Option<&str>| {
            Credentials::github_from_lookup(|name| {
                match name {
                    "GH_TOKEN" => gh,
                    "GITHUB_TOKEN" => github,
                    _ => None,
                }
                .map(str::to_owned)
            })
        };
        assert_eq!(read(None, None), None);
        assert_eq!(read(Some(""), None), None);
        assert_eq!(
            read(Some(""), Some("second")),
            Some(Credentials::github_token("second"))
        );
        assert_eq!(
            read(Some("first"), Some("second")),
            Some(Credentials::github_token("first"))
        );
    }

    #[test]
    fn other_origins_must_be_https_and_bare() {
        assert!(Credentials::for_origin("https://git.example.test", "u", "p").is_some());
        assert_eq!(
            Credentials::for_origin("https://git.example.test:8443/", "u", "p")
                .map(|credentials| credentials.origin().to_owned()),
            Some("https://git.example.test:8443".to_owned())
        );
        assert!(Credentials::for_origin("http://git.example.test", "u", "p").is_none());
        assert!(Credentials::for_origin("https://git.example.test/team", "u", "p").is_none());
        assert!(Credentials::for_origin("https://me@git.example.test", "u", "p").is_none());
    }

    #[test]
    fn http_urls_are_read_in_parts() {
        let url = HttpUrl::parse("https://user:pw@Example.Test:8443/a/b.git?x=1").expect("a url");
        assert!(url.secure && url.userinfo && url.extra);
        assert_eq!(url.host, "example.test");
        assert_eq!(url.port, Some(8443));
        assert_eq!(url.path, "/a/b.git");
        assert_eq!(url.origin(), "https://example.test:8443");
        let v6 = HttpUrl::parse("http://[::1]:3000/a").expect("a url");
        assert_eq!((v6.host.as_str(), v6.port), ("[::1]", Some(3000)));
        assert_eq!(HttpUrl::parse("ssh://example.test/a"), None);
        assert_eq!(HttpUrl::parse("https:///a"), None);
        assert_eq!(HttpUrl::parse("https://exa mple.test/a"), None);
    }

    #[test]
    fn embedded_credentials_are_scrubbed_from_text() {
        assert_eq!(
            scrub_urls("fatal: unable to access 'https://me:pw@example.test/a.git/': 403"),
            "fatal: unable to access 'https://***@example.test/a.git/': 403"
        );
        assert_eq!(
            scrub_urls("see https://example.test/a and ssh://git@host/x"),
            "see https://example.test/a and ssh://***@host/x"
        );
        assert_eq!(scrub_urls("no url here"), "no url here");
    }
}
