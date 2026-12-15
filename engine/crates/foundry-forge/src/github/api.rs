use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, USER_AGENT};
use reqwest::{Method, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::credentials::Secret;
use crate::error::{ErrorKind, Fault, ForgeError};
use crate::model::RepoRef;
use crate::remote::repository_path;

/// The rows GitHub is asked for per page, and the size below which a page is the last.
pub(crate) const PAGE_SIZE: usize = 100;

/// How far a mutation's single write got. The outcome of a failure depends on it: nothing
/// submitted is a refusal, a submitted request whose answer was lost is unknown, and an
/// acknowledged write whose read-back disagrees is a verification failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    /// Nothing was sent that could change the forge.
    NotSubmitted,
    /// The write was sent; GitHub has not answered.
    Submitted,
    /// GitHub answered the write with a success status.
    Acknowledged,
}

/// Where one GitHub instance's APIs are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoints {
    /// The REST root, with no trailing slash: `https://api.github.com`.
    pub rest: String,
    /// The GraphQL endpoint: `https://api.github.com/graphql`.
    pub graphql: String,
}

/// The REST root and the encoded `owner/name` segment of one repository.
#[derive(Debug, Clone)]
pub(crate) struct Loc {
    /// The REST root.
    pub root: String,
    /// `owner/name`, each part percent-encoded.
    pub path: String,
    /// The owner, as written.
    pub owner: String,
    /// The repository name, as written.
    pub name: String,
}

impl Loc {
    /// `<root>/repos/<owner>/<name>`.
    pub(crate) fn repo_url(&self) -> String {
        format!("{}/repos/{}", self.root, self.path)
    }
}

/// `encodeURIComponent`: everything but unreserved characters is percent-encoded.
pub(crate) fn encode_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// One GraphQL error, as GitHub's `errors` document carries it.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GraphqlError {
    /// GitHub's message.
    pub message: String,
    /// `NOT_FOUND`, `FORBIDDEN`, `RATE_LIMITED`, ...
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    /// The response field the error belongs to, by alias when the query gave one.
    #[serde(default)]
    pub path: Option<Vec<Value>>,
}

#[derive(Deserialize)]
struct GraphqlDocument {
    #[serde(default)]
    data: Value,
    #[serde(default)]
    errors: Option<Vec<GraphqlError>>,
}

/// The refusal a GraphQL `errors` document stands for.
pub(crate) fn graphql_refusal(errors: &[GraphqlError]) -> Fault {
    let has = |kind: &str| {
        errors
            .iter()
            .any(|error| error.kind.as_deref() == Some(kind))
    };
    let kind = if has("RATE_LIMITED") {
        ErrorKind::RateLimited
    } else if has("NOT_FOUND") {
        ErrorKind::NotFound
    } else if has("FORBIDDEN") || has("INSUFFICIENT_SCOPES") {
        ErrorKind::Authorization
    } else {
        ErrorKind::ForgeError
    };
    let message = errors
        .first()
        .map(|error| error.message.as_str())
        .unwrap_or("unknown error");
    Fault::refusal(
        kind,
        format!("GitHub GraphQL refused the request: {message}"),
    )
}

/// Read a GitHub answer into the shape an operation needs; a mismatch is a `forge_error` that
/// says the documented shape was not met.
pub(crate) fn shape<T: DeserializeOwned>(value: Value) -> Result<T, Fault> {
    serde_json::from_value(value).map_err(Fault::shape)
}

/// GitHub answers a rate limit with 429, or with 403 carrying `retry-after` or an exhausted
/// `x-ratelimit-remaining`. A 403 with neither header is an authorization failure.
fn rate_limited(status: u16, headers: &HeaderMap) -> bool {
    status == 429
        || (status == 403
            && (headers.contains_key("retry-after")
                || headers
                    .get("x-ratelimit-remaining")
                    .is_some_and(|value| value.as_bytes() == b"0")))
}

/// The error a non-success GitHub status stands for. A 4xx is GitHub's own answer, so nothing
/// was written; anything else leaves a submitted write's fate unknown.
pub(crate) fn response_error(status: u16, headers: &HeaderMap) -> Fault {
    let kind = if rate_limited(status, headers) {
        ErrorKind::RateLimited
    } else if status >= 500 {
        ErrorKind::Unavailable
    } else if status == 404 {
        ErrorKind::NotFound
    } else if status == 401 || status == 403 {
        ErrorKind::Authorization
    } else if status == 409 || status == 422 {
        ErrorKind::Conflict
    } else {
        ErrorKind::ForgeError
    };
    Fault {
        error: ForgeError {
            kind,
            message: format!("GitHub API request failed with HTTP {status}"),
            status: Some(status),
        },
        definitive: (400..500).contains(&status),
    }
}

/// GitHub's plan-specific refusal on the rules endpoint. A generic 403
/// does not establish that the repository cannot have rules.
pub(super) const RULES_NOT_OFFERED: &str =
    "Upgrade to GitHub Pro or make this repository public to enable this feature.";

/// One operation's authenticated access to GitHub.
pub(crate) struct Api {
    client: reqwest::Client,
    /// The same client with redirects left to the caller: a job log answers with a signed URL
    /// that must be fetched without the token.
    bare: reqwest::Client,
    token: Secret,
    endpoints: Endpoints,
}

impl Api {
    pub(crate) fn new(
        client: reqwest::Client,
        bare: reqwest::Client,
        token: Secret,
        endpoints: Endpoints,
    ) -> Self {
        Self {
            client,
            bare,
            token,
            endpoints,
        }
    }

    /// The REST root and encoded path of `repo`; an unparseable path is refused.
    pub(crate) fn loc(&self, repo: &RepoRef) -> Result<Loc, Fault> {
        let Some((owner, name)) = repository_path(&repo.path) else {
            return Err(Fault::refusal(
                ErrorKind::InvalidRequest,
                format!("Invalid GitHub repository path: {}", repo.path),
            ));
        };
        Ok(Loc {
            root: self.endpoints.rest.clone(),
            path: format!("{}/{}", encode_component(&owner), encode_component(&name)),
            owner,
            name,
        })
    }

    /// The REST root, for the few endpoints that belong to no repository.
    pub(crate) fn root(&self) -> &str {
        &self.endpoints.rest
    }

    /// The GraphQL endpoint.
    pub(crate) fn graphql_url(&self) -> &str {
        &self.endpoints.graphql
    }

    fn headers(&self) -> Result<HeaderMap, Fault> {
        let mut authorization = HeaderValue::from_str(&format!("Bearer {}", self.token.expose()))
            .map_err(|_| {
            // The message never echoes the token: only that it cannot be sent.
            Fault::refusal(
                ErrorKind::NoCredential,
                "the GitHub token holds characters an HTTP header cannot carry",
            )
        })?;
        // Keeps the value out of any debug print of the request.
        authorization.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        headers.insert(AUTHORIZATION, authorization);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            "x-github-api-version",
            HeaderValue::from_static("2022-11-28"),
        );
        headers.insert(USER_AGENT, HeaderValue::from_static("foundry-forge-github"));
        Ok(headers)
    }

    /// One authenticated call, answered with any status or lost in transit.
    async fn send_with(
        &self,
        client: &reqwest::Client,
        method: Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<Response, Fault> {
        let mut request = client.request(method, url).headers(self.headers()?);
        if let Some(body) = body {
            request = request.body(body.to_string());
        }
        request
            .send()
            .await
            .map_err(|_| Fault::new(ErrorKind::Unavailable, "GitHub API request failed", false))
    }

    /// One authenticated call that follows redirects.
    pub(crate) async fn send(
        &self,
        method: Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<Response, Fault> {
        self.send_with(&self.client, method, url, body).await
    }

    /// One authenticated call whose redirect, if any, is handed back unfollowed.
    pub(crate) async fn send_unfollowed(&self, url: &str) -> Result<Response, Fault> {
        self.send_with(&self.bare, Method::GET, url, None).await
    }

    /// A plain download with no credential, for the signed URL a log redirect points at.
    pub(crate) async fn download(&self, url: &str) -> Result<Response, reqwest::Error> {
        self.bare.get(url).send().await
    }

    async fn json(response: Response) -> Result<Value, Fault> {
        let bytes = response
            .bytes()
            .await
            .map_err(|_| Fault::plain("GitHub API returned invalid JSON"))?;
        serde_json::from_slice(&bytes).map_err(|_| Fault::plain("GitHub API returned invalid JSON"))
    }

    /// A read: `GET url`, answered as JSON.
    pub(crate) async fn get(&self, url: &str) -> Result<Value, Fault> {
        let response = self.send(Method::GET, url, None).await?;
        if !response.status().is_success() {
            let mut fault = response_error(response.status().as_u16(), response.headers());
            if fault.error.kind == ErrorKind::Authorization
                && fault.error.status == Some(403)
                && url.contains("/rules/branches/")
                && url.ends_with("&page=1")
                && Self::json(response)
                    .await
                    .is_ok_and(|v| v["message"] == RULES_NOT_OFFERED)
            {
                fault.error.message = RULES_NOT_OFFERED.to_owned();
            }
            return Err(fault);
        }
        Self::json(response).await
    }

    /// A read parsed into `T`.
    pub(crate) async fn get_as<T: DeserializeOwned>(&self, url: &str) -> Result<T, Fault> {
        shape(self.get(url).await?)
    }

    /// The one write of a mutation. `phase` is moved to `Submitted` before the request leaves
    /// and to `Acknowledged` once GitHub answers with a success status, which is the moment a
    /// write stops being merely submitted and becomes one whose effect must be verified.
    pub(crate) async fn write(
        &self,
        method: Method,
        url: &str,
        body: Option<&Value>,
        phase: &mut Phase,
    ) -> Result<Value, Fault> {
        *phase = Phase::Submitted;
        let response = self.send(method, url, body).await?;
        if !response.status().is_success() {
            return Err(response_error(
                response.status().as_u16(),
                response.headers(),
            ));
        }
        *phase = Phase::Acknowledged;
        Self::json(response).await
    }

    /// A write whose answer carries no body, such as a `DELETE`.
    pub(crate) async fn write_empty(
        &self,
        method: Method,
        url: &str,
        phase: &mut Phase,
    ) -> Result<(), Fault> {
        *phase = Phase::Submitted;
        let response = self.send(method, url, None).await?;
        if !response.status().is_success() {
            return Err(response_error(
                response.status().as_u16(),
                response.headers(),
            ));
        }
        *phase = Phase::Acknowledged;
        Ok(())
    }

    /// A write that is one step of several and does not by itself decide the mutation's phase.
    pub(crate) async fn post(
        &self,
        method: Method,
        url: &str,
        body: &Value,
    ) -> Result<Value, Fault> {
        let response = self.send(method, url, Some(body)).await?;
        if !response.status().is_success() {
            return Err(response_error(
                response.status().as_u16(),
                response.headers(),
            ));
        }
        Self::json(response).await
    }

    /// Every row of a listing whose pages are JSON arrays: `per_page=100&page=N` until a page
    /// comes back short.
    pub(crate) async fn pages<T: DeserializeOwned>(&self, base_url: &str) -> Result<Vec<T>, Fault> {
        self.pages_with(base_url, shape::<Vec<T>>).await
    }

    /// Every row of a listing whose pages wrap their rows in an object.
    pub(crate) async fn pages_with<T>(
        &self,
        base_url: &str,
        read_page: impl Fn(Value) -> Result<Vec<T>, Fault>,
    ) -> Result<Vec<T>, Fault> {
        let separator = if base_url.contains('?') { '&' } else { '?' };
        let mut values = Vec::new();
        let mut page = 1u32;
        loop {
            let url = format!("{base_url}{separator}per_page={PAGE_SIZE}&page={page}");
            let rows = read_page(self.get(&url).await?)?;
            let last = rows.len() < PAGE_SIZE;
            values.extend(rows);
            if last {
                return Ok(values);
            }
            page += 1;
        }
    }

    /// One GraphQL call, answered with its data and its errors. GitHub answers 200 with an
    /// `errors` document for a query it rejects, so a caller reads the errors rather than
    /// trusting the status.
    pub(crate) async fn graphql_document(
        &self,
        query: &str,
        variables: Value,
    ) -> Result<(Value, Vec<GraphqlError>), Fault> {
        let body = json!({ "query": query, "variables": variables });
        let raw = self
            .post(Method::POST, &self.endpoints.graphql, &body)
            .await?;
        let document: GraphqlDocument = shape(raw)?;
        Ok((document.data, document.errors.unwrap_or_default()))
    }

    /// One GraphQL read that any error refuses.
    pub(crate) async fn graphql(&self, query: &str, variables: Value) -> Result<Value, Fault> {
        let (data, errors) = self.graphql_document(query, variables).await?;
        if !errors.is_empty() {
            return Err(graphql_refusal(&errors));
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(status: u16, headers: &[(&'static str, &'static str)]) -> (ErrorKind, bool) {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.insert(*name, HeaderValue::from_static(value));
        }
        let fault = response_error(status, &map);
        (fault.error.kind, fault.definitive)
    }

    #[test]
    fn maps_a_status_to_the_kind_a_caller_acts_on() {
        assert_eq!(kind(429, &[]), (ErrorKind::RateLimited, true));
        assert_eq!(
            kind(403, &[("retry-after", "60")]),
            (ErrorKind::RateLimited, true)
        );
        assert_eq!(
            kind(403, &[("x-ratelimit-remaining", "0")]),
            (ErrorKind::RateLimited, true)
        );
        assert_eq!(
            kind(403, &[("x-ratelimit-remaining", "12")]),
            (ErrorKind::Authorization, true)
        );
        assert_eq!(kind(401, &[]), (ErrorKind::Authorization, true));
        assert_eq!(kind(404, &[]), (ErrorKind::NotFound, true));
        assert_eq!(kind(409, &[]), (ErrorKind::Conflict, true));
        assert_eq!(kind(422, &[]), (ErrorKind::Conflict, true));
        assert_eq!(kind(400, &[]), (ErrorKind::ForgeError, true));
        assert_eq!(kind(500, &[]), (ErrorKind::Unavailable, false));
        assert_eq!(kind(503, &[]), (ErrorKind::Unavailable, false));
        assert_eq!(kind(302, &[]), (ErrorKind::ForgeError, false));
        let fault = response_error(404, &HeaderMap::new());
        assert_eq!(
            fault.error.message,
            "GitHub API request failed with HTTP 404"
        );
        assert_eq!(fault.error.status, Some(404));
    }

    #[test]
    fn encodes_a_component_as_javascript_does() {
        assert_eq!(encode_component("acme"), "acme");
        assert_eq!(encode_component("a b/c"), "a%20b%2Fc");
        assert_eq!(encode_component("is:issue \"x\""), "is%3Aissue%20%22x%22");
        assert_eq!(encode_component("-_.!~*'()"), "-_.!~*'()");
        assert_eq!(encode_component("é"), "%C3%A9");
    }

    #[test]
    fn maps_graphql_errors_by_type() {
        let error = |kind: Option<&str>| GraphqlError {
            message: "nope".to_owned(),
            kind: kind.map(str::to_owned),
            path: None,
        };
        let of = |errors: &[GraphqlError]| graphql_refusal(errors).error.kind;
        assert_eq!(of(&[error(Some("NOT_FOUND"))]), ErrorKind::NotFound);
        assert_eq!(of(&[error(Some("FORBIDDEN"))]), ErrorKind::Authorization);
        assert_eq!(
            of(&[error(Some("INSUFFICIENT_SCOPES"))]),
            ErrorKind::Authorization
        );
        assert_eq!(
            of(&[error(Some("NOT_FOUND")), error(Some("RATE_LIMITED"))]),
            ErrorKind::RateLimited
        );
        assert_eq!(of(&[error(None)]), ErrorKind::ForgeError);
        assert_eq!(
            graphql_refusal(&[error(None)]).error.message,
            "GitHub GraphQL refused the request: nope"
        );
        assert_eq!(
            graphql_refusal(&[]).error.message,
            "GitHub GraphQL refused the request: unknown error"
        );
    }
}
