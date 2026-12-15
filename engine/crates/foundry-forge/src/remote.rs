use reqwest::Url;

use crate::error::{ErrorKind, Fault};
use crate::model::{RepoRef, ResolvedSubject, SubjectKind};

/// The `owner` and `name` of an `owner/name` path; `None` for anything else. Surrounding
/// slashes and a `.git` suffix are dropped; `.` and `..` segments are refused.
pub(crate) fn repository_path(path: &str) -> Option<(String, String)> {
    let trimmed = path.trim_matches('/');
    let mut parts = trimmed.split('/');
    let owner = parts.next()?;
    let name = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let name = name.strip_suffix(".git").unwrap_or(name);
    if [owner, name]
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return None;
    }
    Some((owner.to_owned(), name.to_owned()))
}

/// A remote URL with the identity WHATWG normalization would drop: the port as written and the
/// path before dot segments are resolved.
struct RemoteUrl {
    url: Url,
    /// Lowercase host, with the port whenever the remote wrote one.
    host: String,
    /// The path exactly as written, up to a `?` or `#`.
    pathname: String,
}

fn parse_remote_url(value: &str) -> Option<RemoteUrl> {
    let url = Url::parse(value).ok()?;
    let scheme_end = value.find("://")?;
    let scheme = &value[..scheme_end];
    let mut scheme_chars = scheme.chars();
    if !scheme_chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        || !scheme_chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    {
        return None;
    }
    let rest = &value[scheme_end + 3..];
    let authority_end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let after = &rest[authority_end..];
    let path_end = after.find(['?', '#']).unwrap_or(after.len());
    let hostname = url.host_str().unwrap_or("");
    let written_port = authority
        .rsplit_once(':')
        .map(|(_, digits)| digits)
        .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|digits| digits.parse::<u32>().ok());
    let host = match (written_port, url.port()) {
        (Some(port), _) => format!("{hostname}:{port}"),
        (None, Some(port)) => format!("{hostname}:{port}"),
        (None, None) => hostname.to_owned(),
    };
    Some(RemoteUrl {
        url,
        host: host.to_lowercase(),
        pathname: after[..path_end].to_owned(),
    })
}

/// `decodeURIComponent`: percent-decoding that fails on a malformed or non-UTF-8 sequence.
fn decode_uri_component(text: &str) -> Result<String, Fault> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes
                .get(index + 1..index + 3)
                .and_then(|pair| std::str::from_utf8(pair).ok())
                .and_then(|pair| u8::from_str_radix(pair, 16).ok());
            match hex {
                Some(byte) => {
                    out.push(byte);
                    index += 3;
                }
                None => return Err(Fault::plain("URI malformed")),
            }
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| Fault::plain("URI malformed"))
}

fn parse_url_remote(value: &str) -> Result<Option<RepoRef>, Fault> {
    let Some(parsed) = parse_remote_url(value) else {
        return Err(Fault::refusal(
            ErrorKind::InvalidRequest,
            "GitHub remote is not a valid URL",
        ));
    };
    let scheme = parsed.url.scheme();
    if !matches!(scheme, "http" | "https" | "ssh") {
        return Ok(None);
    }
    if parsed
        .url
        .password()
        .is_some_and(|password| !password.is_empty())
        || (scheme != "ssh" && !parsed.url.username().is_empty())
    {
        return Err(Fault::refusal(
            ErrorKind::InvalidRequest,
            "GitHub remote must not contain credentials",
        ));
    }
    if value.contains('?') || value.contains('#') {
        return Err(Fault::refusal(
            ErrorKind::InvalidRequest,
            "GitHub remote must not contain a query or fragment",
        ));
    }
    let decoded = decode_uri_component(&parsed.pathname)?;
    if scheme != "ssh" && decoded.contains('\\') {
        return Ok(None);
    }
    // Both the path as written and the path the URL parser normalized must name a repository,
    // so a dot segment can never smuggle another one in.
    if repository_path(&decoded).is_none() {
        return Ok(None);
    }
    let Some((owner, name)) = repository_path(&decode_uri_component(parsed.url.path())?) else {
        return Ok(None);
    };
    Ok(Some(RepoRef::new(parsed.host, format!("{owner}/{name}"))))
}

/// Split git's scp-like `[user@]host:path`. `user_class` and `host_class` say which characters
/// each part may hold; the two callers differ on them exactly as the reference's two patterns do.
fn scp_like<'a>(
    value: &'a str,
    user_ok: impl Fn(char) -> bool,
    host_ok: impl Fn(char) -> bool,
) -> Option<(&'a str, &'a str)> {
    let split = |candidate: &'a str| -> Option<(&'a str, &'a str)> {
        let (host, path) = candidate.split_once(':')?;
        let single_line = !path.contains(['\n', '\r', '\u{2028}', '\u{2029}']);
        (!host.is_empty() && host.chars().all(&host_ok) && !path.is_empty() && single_line)
            .then_some((host, path))
    };
    if let Some((user, rest)) = value.split_once('@')
        && !user.is_empty()
        && user.chars().all(&user_ok)
        && let Some(found) = split(rest)
    {
        return Some(found);
    }
    split(value)
}

/// The repository a git remote names: an `http`, `https` or `ssh` URL, or git's scp-like
/// `git@host:owner/name.git`. `Ok(None)` when the remote names no repository; an error when it
/// is a URL this engine refuses to read, such as one that carries credentials.
pub(crate) fn parse_remote(remote: Option<&str>) -> Result<Option<RepoRef>, Fault> {
    let Some(value) = remote.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if value.contains("://") {
        return parse_url_remote(value);
    }
    // The optional user of the scp-like form is transport identity, not an HTTP credential,
    // and is dropped here.
    let Some((host, path)) = scp_like(
        value,
        |c| !matches!(c, '@' | '/' | ':') && !c.is_whitespace(),
        |c| !matches!(c, '/' | ':') && !c.is_whitespace(),
    ) else {
        return Ok(None);
    };
    Ok(repository_path(path)
        .map(|(owner, name)| RepoRef::new(host.to_lowercase(), format!("{owner}/{name}"))))
}

/// The issue or pull request a GitHub web URL names: `<repository>/issues/<n>` or
/// `<repository>/pull/<n>`. A query or fragment, such as a link to one comment, is ignored.
pub(crate) fn parse_subject_url(
    value: Option<&str>,
) -> Result<Option<(RepoRef, ResolvedSubject)>, Fault> {
    let trimmed = value.map(str::trim).unwrap_or("");
    let cut = trimmed.find(['?', '#']).unwrap_or(trimmed.len());
    let text = &trimmed[..cut];
    let text = text.strip_suffix('/').unwrap_or(text);
    let Some((before, number)) = text.rsplit_once('/') else {
        return Ok(None);
    };
    let Some((repository, segment)) = before.rsplit_once('/') else {
        return Ok(None);
    };
    let kind = match segment {
        "issues" => SubjectKind::Issue,
        "pull" => SubjectKind::Pr,
        _ => return Ok(None),
    };
    let digits = !number.is_empty()
        && !number.starts_with('0')
        && number.bytes().all(|byte| byte.is_ascii_digit());
    let after_scheme = repository
        .strip_prefix("https://")
        .or_else(|| repository.strip_prefix("http://"));
    if !digits || !after_scheme.is_some_and(|rest| !rest.is_empty()) {
        return Ok(None);
    }
    let Ok(number) = number.parse::<u64>() else {
        return Ok(None);
    };
    Ok(parse_url_remote(repository)?.map(|repo| (repo, ResolvedSubject { kind, number })))
}

/// The forge host a remote names, lowercase, or `None` for a local path or anything that is
/// not a remote. This decides which forge serves a `resolve` before the remote is parsed.
pub fn remote_host(remote: Option<&str>) -> Option<String> {
    let remote = remote.filter(|remote| !remote.is_empty())?;
    let bytes = remote.as_bytes();
    let local_path = matches!(bytes[0], b'.' | b'/' | b'~')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'));
    if local_path {
        return None;
    }
    if !remote.contains("://")
        && let Some((host, _)) = scp_like(
            remote,
            |c| c != '@' && !c.is_whitespace(),
            |c| !matches!(c, ':' | '/') && !c.is_whitespace(),
        )
    {
        return Some(host.trim().to_lowercase());
    }
    let parsed = parse_remote_url(remote.trim())?;
    matches!(parsed.url.scheme(), "http" | "https" | "ssh" | "git")
        .then(|| parsed.host.trim().to_lowercase())
}

/// The repository a checkout's remote URL names, the way `forge resolve` reads it. `Ok(None)`
/// when the remote is a local path, another forge's URL shape, or not a remote at all.
pub fn repo_from_remote(remote: &str) -> Result<Option<RepoRef>, crate::error::ForgeError> {
    parse_remote(Some(remote)).map_err(|fault| fault.error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(remote: &str) -> Option<RepoRef> {
        parse_remote(Some(remote)).ok().flatten()
    }

    #[test]
    fn reads_the_remote_forms_git_writes() {
        let expected = Some(RepoRef::new("github.com", "acme/widgets"));
        assert_eq!(repo("https://github.com/acme/widgets.git"), expected);
        assert_eq!(repo("https://github.com/acme/widgets"), expected);
        assert_eq!(repo("https://github.com/acme/widgets/"), expected);
        assert_eq!(repo("git@github.com:acme/widgets.git"), expected);
        assert_eq!(repo("ssh://git@github.com/acme/widgets.git"), expected);
        assert_eq!(repo("  https://GitHub.com/acme/widgets  "), expected);
        assert_eq!(
            repo("https://github.example.com:8443/acme/widgets"),
            Some(RepoRef::new("github.example.com:8443", "acme/widgets"))
        );
        // An explicit default port is kept: it is part of how the remote was written.
        assert_eq!(
            repo("https://github.com:443/acme/widgets"),
            Some(RepoRef::new("github.com:443", "acme/widgets"))
        );
    }

    #[test]
    fn names_no_repository_for_other_shapes() {
        assert_eq!(repo(""), None);
        assert_eq!(repo("/srv/git/widgets.git"), None);
        assert_eq!(repo("https://github.com/acme"), None);
        assert_eq!(repo("https://github.com/acme/widgets/extra"), None);
        assert_eq!(repo("https://github.com/acme/.."), None);
        assert_eq!(repo("git://github.com/acme/widgets.git"), None);
        assert_eq!(repo("ftp://github.com/acme/widgets.git"), None);
        assert_eq!(repo("github.com/acme/widgets"), None);
        assert_eq!(parse_remote(None).ok().flatten(), None);
    }

    #[test]
    fn refuses_a_remote_that_carries_credentials_or_a_query() {
        let credentials = parse_remote(Some("https://user:secret@github.com/acme/widgets"));
        let fault = credentials.err().map(|fault| fault.error);
        assert_eq!(
            fault.as_ref().map(|error| error.message.as_str()),
            Some("GitHub remote must not contain credentials")
        );
        assert_eq!(
            fault.map(|error| error.kind),
            Some(ErrorKind::InvalidRequest)
        );
        let user_only = parse_remote(Some("https://user@github.com/acme/widgets"));
        assert!(user_only.is_err());
        let query = parse_remote(Some("https://github.com/acme/widgets?x=1"));
        assert_eq!(
            query.err().map(|fault| fault.error.message),
            Some("GitHub remote must not contain a query or fragment".to_owned())
        );
        let invalid = parse_remote(Some("https://"));
        assert_eq!(
            invalid.err().map(|fault| fault.error.message),
            Some("GitHub remote is not a valid URL".to_owned())
        );
    }

    #[test]
    fn reads_issue_and_pull_request_urls() {
        let subject = |url: &str| parse_subject_url(Some(url)).ok().flatten();
        let repo = RepoRef::new("github.com", "acme/widgets");
        assert_eq!(
            subject("https://github.com/acme/widgets/issues/12"),
            Some((
                repo.clone(),
                ResolvedSubject {
                    kind: SubjectKind::Issue,
                    number: 12
                }
            ))
        );
        assert_eq!(
            subject("https://github.com/acme/widgets/pull/7/#issuecomment-1"),
            Some((
                repo.clone(),
                ResolvedSubject {
                    kind: SubjectKind::Pr,
                    number: 7
                }
            ))
        );
        assert_eq!(
            subject("https://github.com/acme/widgets/pull/7?diff=split"),
            Some((
                repo,
                ResolvedSubject {
                    kind: SubjectKind::Pr,
                    number: 7
                }
            ))
        );
        assert_eq!(subject("https://github.com/acme/widgets/pull/07"), None);
        assert_eq!(subject("https://github.com/acme/widgets/pulls/7"), None);
        assert_eq!(subject("https://github.com/acme/widgets"), None);
        assert_eq!(subject("git@github.com:acme/widgets/issues/1"), None);
    }

    #[test]
    fn names_the_host_a_remote_is_served_by() {
        assert_eq!(
            remote_host(Some("git@github.com:acme/widgets.git")).as_deref(),
            Some("github.com")
        );
        assert_eq!(
            remote_host(Some("https://GitHub.com/acme/widgets")).as_deref(),
            Some("github.com")
        );
        assert_eq!(
            remote_host(Some("git://github.com/acme/widgets")).as_deref(),
            Some("github.com")
        );
        assert_eq!(remote_host(Some("./local")), None);
        assert_eq!(remote_host(Some("/srv/git/x.git")), None);
        assert_eq!(remote_host(Some("~/x")), None);
        assert_eq!(remote_host(Some("C:\\repos\\x")), None);
        assert_eq!(remote_host(Some("file:///srv/x")), None);
        assert_eq!(remote_host(None), None);
        assert_eq!(remote_host(Some("")), None);
    }
}
