use std::fmt;

use serde::{Deserialize, Deserializer};

use crate::error::{ErrorKind, Fault};
use crate::github::api::Loc;
use crate::model::{
    AccountType, Actor, ItemRef, ItemState, PrRecord, PrState, RepoRef, SubjectKind, SubjectRecord,
    SubjectRef,
};

/// An id GitHub sends as a number over REST and sometimes as a string.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum Id {
    /// A REST database id.
    Number(i64),
    /// A string id.
    Text(String),
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Id::Number(number) => write!(f, "{number}"),
            Id::Text(text) => f.write_str(text),
        }
    }
}

/// Reads `Some(value)` for a key that is present, even when its value is `null`, so an absent
/// key (`None`) is told apart from an explicit null (`Some(None)`).
pub(crate) fn present<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Reads `true` for a key that is present, whatever its value.
pub(crate) fn exists<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| true)
}

/// A REST user.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct User {
    /// The account id.
    pub id: Id,
    /// The login.
    #[serde(default)]
    pub login: Option<String>,
    /// REST `type`; GitHub also reports kinds the forge contract does not name.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
}

/// Maps REST `user.type` or GraphQL `__typename`; any other account kind is `None`.
pub(crate) fn account_type(name: Option<&str>) -> Option<AccountType> {
    match name {
        Some("User") => Some(AccountType::User),
        Some("Bot") => Some(AccountType::Bot),
        Some("Organization") => Some(AccountType::Organization),
        _ => None,
    }
}

/// A REST user as a forge actor.
pub(crate) fn actor(host: &str, user: Option<&User>) -> Option<Actor> {
    user.map(|user| Actor {
        host: host.to_owned(),
        id: user.id.to_string(),
        login: user.login.clone(),
        account_type: account_type(user.kind.as_deref()),
    })
}

/// A response without `user` reports no author rather than claiming the forge has none.
pub(crate) fn author_field(host: &str, user: &Option<Option<User>>) -> Option<Option<Actor>> {
    user.as_ref().map(|user| actor(host, user.as_ref()))
}

/// The selection [`GraphqlActor`] reads from a GraphQL `Actor`.
pub(crate) const GRAPHQL_ACTOR_FIELDS: &str = "__typename login ... on Node{id} ... on User{databaseId} ... on Bot{databaseId} ... on Organization{databaseId} ... on Mannequin{databaseId}";

/// A GraphQL `Actor`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GraphqlActor {
    /// `User`, `Bot`, `Organization`, `Mannequin`, ...
    #[serde(default, rename = "__typename")]
    pub typename: Option<String>,
    /// The login.
    pub login: String,
    /// The node id.
    pub id: String,
    /// The database id, the number REST and webhooks report.
    #[serde(default, rename = "databaseId")]
    pub database_id: Option<i64>,
}

/// A GraphQL actor as a forge actor. `id` is the database id; an author kind GitHub gives no
/// database id keeps its node id, which survives a rename as the login does not.
pub(crate) fn graphql_actor(host: &str, author: Option<&GraphqlActor>) -> Option<Actor> {
    author.map(|author| Actor {
        host: host.to_owned(),
        id: match author.database_id {
            Some(id) => id.to_string(),
            None => author.id.clone(),
        },
        login: Some(author.login.clone()),
        account_type: account_type(author.typename.as_deref()),
    })
}

/// A label on an item.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct LabelName {
    /// The label's name.
    pub name: String,
}

/// An issue as the issues endpoint serves it. The endpoint serves pull requests too, and only
/// `pull_request` distinguishes them.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Issue {
    pub number: u64,
    pub repository_url: String,
    pub labels: Vec<LabelName>,
    pub html_url: String,
    pub title: String,
    pub body: Option<String>,
    pub state: ItemState,
    #[serde(default)]
    pub state_reason: Option<String>,
    #[serde(default, deserialize_with = "exists")]
    pub pull_request: bool,
    #[serde(default, deserialize_with = "present")]
    pub user: Option<Option<User>>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

impl Issue {
    /// The label names on the item.
    pub(crate) fn label_names(&self) -> Vec<String> {
        self.labels.iter().map(|label| label.name.clone()).collect()
    }

    /// The body, empty when GitHub has none.
    pub(crate) fn body_text(&self) -> &str {
        self.body.as_deref().unwrap_or("")
    }
}

/// What identifies an item read from the issues or search endpoint.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ItemFacts<'a> {
    pub number: u64,
    pub repository_url: &'a str,
    pub html_url: &'a str,
    pub state: ItemState,
    pub pull_request: bool,
}

impl Issue {
    /// The identity facts of the item.
    pub(crate) fn facts(&self) -> ItemFacts<'_> {
        ItemFacts {
            number: self.number,
            repository_url: &self.repository_url,
            html_url: &self.html_url,
            state: self.state,
            pull_request: self.pull_request,
        }
    }
}

/// The record of an item read from the issues endpoint, once it is proven to be the item that
/// was asked for: same number, same repository.
pub(crate) fn item_record(
    loc: &Loc,
    repo: &RepoRef,
    item: ItemFacts<'_>,
    number: u64,
) -> Result<SubjectRecord, Fault> {
    if item.number != number || item.repository_url.to_lowercase() != loc.repo_url().to_lowercase()
    {
        return Err(Fault::refusal(
            ErrorKind::InvalidResponse,
            "GitHub item read-back did not match the requested identity",
        ));
    }
    Ok(SubjectRecord {
        item: ItemRef::new(repo.clone(), item.number),
        kind: if item.pull_request {
            SubjectKind::Pr
        } else {
            SubjectKind::Issue
        },
        url: item.html_url.to_owned(),
        state: item.state,
    })
}

fn kind_words(kind: SubjectKind) -> &'static str {
    match kind {
        SubjectKind::Pr => "a pull request",
        SubjectKind::Issue => "an issue",
    }
}

/// The record of the subject a caller named, once GitHub agrees it is of that kind. One
/// endpoint serves issues and pull requests, so the kind is proved before anything is written.
pub(crate) fn subject_record(
    loc: &Loc,
    subject: &SubjectRef,
    item: &Issue,
) -> Result<SubjectRecord, Fault> {
    let record = item_record(loc, &subject.item.repo, item.facts(), subject.item.number)?;
    if record.kind != subject.kind {
        return Err(Fault::refusal(
            ErrorKind::InvalidRequest,
            format!(
                "GitHub item {} is {}, not {}",
                subject.item.number,
                kind_words(record.kind),
                kind_words(subject.kind)
            ),
        ));
    }
    Ok(record)
}

/// The repository a pull request's head lives in.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PullRepo {
    pub full_name: String,
}

/// One side of a pull request.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PullSide {
    #[serde(rename = "ref")]
    pub branch: String,
    pub sha: String,
    #[serde(default)]
    pub repo: Option<PullRepo>,
}

/// A pull request as the pulls endpoint serves it.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Pull {
    pub number: u64,
    pub node_id: String,
    pub html_url: String,
    pub title: String,
    pub body: Option<String>,
    pub state: ItemState,
    pub draft: bool,
    /// Present on a pull request read by number, absent from a listing.
    #[serde(default)]
    pub merged: Option<bool>,
    #[serde(default)]
    pub merge_commit_sha: Option<String>,
    #[serde(default)]
    pub maintainer_can_modify: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub user: Option<Option<User>>,
    pub created_at: String,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
    #[serde(default)]
    pub merged_by: Option<User>,
    pub head: PullSide,
    pub base: PullSide,
}

impl Pull {
    /// Whether GitHub reports the pull request merged.
    pub(crate) fn is_merged(&self) -> bool {
        self.merged == Some(true)
    }

    /// Open, closed or merged.
    pub(crate) fn pr_state(&self) -> PrState {
        if self.is_merged() {
            PrState::Merged
        } else if self.state == ItemState::Closed {
            PrState::Closed
        } else {
            PrState::Open
        }
    }

    /// The body, empty when GitHub has none.
    pub(crate) fn body_text(&self) -> &str {
        self.body.as_deref().unwrap_or("")
    }
}

/// A pull request's forge record, for the repository the caller addressed.
pub(crate) fn pr_record(repo: &RepoRef, pull: &Pull) -> PrRecord {
    PrRecord {
        repo: repo.clone(),
        number: pull.number,
        schema_version: 1,
        url: pull.html_url.clone(),
        head: pull.head.branch.clone(),
        base: pull.base.branch.clone(),
        is_draft: pull.draft,
        state: pull.pr_state(),
        head_repo: pull
            .head
            .repo
            .as_ref()
            .map(|head| RepoRef::new(repo.host.clone(), head.full_name.clone())),
        head_revision: Some(pull.head.sha.clone()),
        base_revision: Some(pull.base.sha.clone()),
        maintainer_can_modify: pull.maintainer_can_modify,
    }
}

/// A conversation comment as the issue-comments endpoint serves it.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct IssueComment {
    pub id: Id,
    pub html_url: String,
    pub issue_url: String,
    pub body: Option<String>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

impl IssueComment {
    /// The body, empty when GitHub has none.
    pub(crate) fn body_text(&self) -> &str {
        self.body.as_deref().unwrap_or("")
    }
}
