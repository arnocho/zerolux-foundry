use serde_json::{Map, Value};

use crate::b64;
use crate::model::{
    CheckUnit, CheckUnitKind, CloseReason, CommitSelector, ForgeRequest, HeadState, ItemRef,
    MergeConditions, MergeMethod, PrSelector, RepoRef, ReviewComment, SearchState, SubjectKind,
    SubjectRef,
};

/// The operations this engine serves through the CLI, in the order the original help lists them.
pub const OPERATIONS: [&str; 28] = [
    "resolve",
    "checks.state",
    "checks.commit",
    "checks.logs",
    "workitem.view",
    "workitem.create",
    "workitem.label.add",
    "workitem.label.remove",
    "workitem.assignee.add",
    "actor.self",
    "repo.overview",
    "workitem.list",
    "workitem.label.added",
    "workitem.search",
    "workitem.comment.upsert",
    "workitem.close",
    "workitem.comments",
    "pr.view",
    "pr.create",
    "pr.ready",
    "pr.close",
    "pr.merge",
    "pr.reviews",
    "pr.threads",
    "pr.merge-state",
    "pr.files",
    "pr.review.submit",
    "attachment.put",
];

/// Operations Legacy 0.18 has and this engine leaves out, because nothing in the pack, the
/// console or the factory calls them. The CLI answers them `unsupported_op`.
pub const NOT_PORTED: [&str; 14] = [
    "metadata",
    "workitem.labels.set",
    "workitem.assignee.remove",
    "workitem.opened",
    "workitem.edit-body",
    "repo.labels.list",
    "repo.label.ensure",
    "pr.edit-body",
    "pr.draft",
    "checks.rerun",
    "repo.file",
    "pr.thread.reply",
    "pr.thread.resolve",
    "comment.upsert",
];

/// The most decoded bytes one `attachment.put` stores.
pub const ATTACHMENT_MAX_BYTES: usize = 5 * 1024 * 1024;
/// The most log bytes one `checks.logs` returns.
pub const CHECKS_LOGS_MAX_BYTES: u64 = 1024 * 1024;
/// The log bytes `checks.logs` returns when none is asked for.
pub const CHECKS_LOGS_DEFAULT_BYTES: u64 = 64 * 1024;
/// The most matches one `workitem.search` returns.
pub const WORKITEM_SEARCH_MAX_LIMIT: u64 = 100;
/// The matches `workitem.search` returns when none is asked for.
pub const WORKITEM_SEARCH_DEFAULT_LIMIT: u64 = 30;
/// The most items each list of one `repo.overview` holds.
pub const REPO_OVERVIEW_MAX_LIMIT: u64 = 20;
/// The items each list of `repo.overview` holds when none is asked for.
pub const REPO_OVERVIEW_DEFAULT_LIMIT: u64 = 5;

const NAMED_ONCE: &str = "name the forge by exactly one of host, remote or repo";
const REVIEW_KEY_PATTERN: &str = "/^[A-Za-z0-9._:-]{1,128}$/";

/// One refused field of a request: where, and what the schema expected there. The message
/// describes the expected type, never the supplied value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// The dotted path of the field; empty for the request as a whole.
    pub path: String,
    /// What was expected.
    pub message: String,
    /// Whether the issue stops the checks that follow on the same value, as a type mismatch
    /// does and a size or format mismatch does not.
    aborting: bool,
}

/// A request the schema refuses, with every refused field.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.fields())]
pub struct InvalidRequest {
    /// The refused fields, in schema order.
    pub issues: Vec<Issue>,
}

/// How many refused fields a message names before it only counts the rest.
const NAMED_FIELDS: usize = 6;

impl InvalidRequest {
    /// The refused fields as the original error message names them: `path: message` joined by
    /// `; `, at most six, then `and N more`.
    pub fn fields(&self) -> String {
        let mut named: Vec<String> = self
            .issues
            .iter()
            .take(NAMED_FIELDS)
            .map(|issue| {
                let path = if issue.path.is_empty() {
                    "(request)"
                } else {
                    issue.path.as_str()
                };
                format!("{path}: {}", issue.message)
            })
            .collect();
        let rest = self.issues.len().saturating_sub(named.len());
        if rest > 0 {
            named.push(format!("and {rest} more"));
        }
        named.join("; ")
    }
}

/// What `forge check` asks about: the forge by exactly one of a host, a remote or a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckTarget {
    /// A bare host. Names no repository, so the check makes no read.
    Host(String),
    /// A git remote, resolved to its repository for the check's one read.
    Remote(String),
    /// A repository.
    Repo(RepoRef),
}

/// `forge check`: before a run spends, whether this engine serves the forge, supports the
/// named operations and holds a credential the forge accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRequest {
    /// The operations the caller is about to use.
    pub operations: Vec<String>,
    /// The forge they will be used on.
    pub target: CheckTarget,
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn received(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn one_of(options: &[&str]) -> String {
    let quoted: Vec<String> = options
        .iter()
        .map(|option| format!("\"{option}\""))
        .collect();
    format!("Invalid option: expected one of {}", quoted.join("|"))
}

/// The issue collector every reader writes to. A reader that refuses a value records the
/// issue and answers a placeholder, so one pass names every refused field.
#[derive(Default)]
struct Reader {
    issues: Vec<Issue>,
}

impl Reader {
    fn refuse(&mut self, path: &str, message: impl Into<String>) {
        self.issues.push(Issue {
            path: path.to_owned(),
            message: message.into(),
            aborting: true,
        });
    }

    /// A size, format or custom-rule mismatch: the checks after it still run.
    fn note(&mut self, path: &str, message: impl Into<String>) {
        self.issues.push(Issue {
            path: path.to_owned(),
            message: message.into(),
            aborting: false,
        });
    }

    fn expected(&mut self, path: &str, what: &str, value: Option<&Value>) {
        self.refuse(
            path,
            format!(
                "Invalid input: expected {what}, received {}",
                received(value)
            ),
        );
    }

    fn object<'a>(
        &mut self,
        value: Option<&'a Value>,
        path: &str,
    ) -> Option<&'a Map<String, Value>> {
        match value {
            Some(Value::Object(map)) => Some(map),
            other => {
                self.expected(path, "object", other);
                None
            }
        }
    }

    fn string(&mut self, value: Option<&Value>, path: &str) -> Option<String> {
        match value {
            Some(Value::String(text)) => Some(text.clone()),
            other => {
                self.expected(path, "string", other);
                None
            }
        }
    }

    /// `z.string().min(1)`.
    fn text(&mut self, value: Option<&Value>, path: &str) -> String {
        let text = self.string(value, path).unwrap_or_else(|| "?".to_owned());
        if text.is_empty() {
            self.note(path, "Too small: expected string to have >=1 characters");
        }
        text
    }

    /// `z.string().trim().min(1)`: repository hosts and paths, and git object ids.
    fn trimmed(&mut self, value: Option<&Value>, path: &str) -> String {
        let text = self
            .string(value, path)
            .map(|text| text.trim().to_owned())
            .unwrap_or_else(|| "?".to_owned());
        if text.is_empty() {
            self.note(path, "Too small: expected string to have >=1 characters");
        }
        text
    }

    fn optional_text(&mut self, value: Option<&Value>, path: &str) -> Option<String> {
        value.map(|value| self.text(Some(value), path))
    }

    fn optional_trimmed(&mut self, value: Option<&Value>, path: &str) -> Option<String> {
        value.map(|value| self.trimmed(Some(value), path))
    }

    /// `z.number().int().positive()` with an optional `.max(n)`.
    fn positive(&mut self, value: Option<&Value>, path: &str, max: Option<u64>) -> u64 {
        let Some(Value::Number(number)) = value else {
            self.expected(path, "number", value);
            return 1;
        };
        let integer = number.as_u64().map(i128::from).or_else(|| {
            number.as_i64().map(i128::from).or_else(|| {
                // JSON `5.0` is the integer 5 to a JavaScript reader.
                number
                    .as_f64()
                    .filter(|float| float.fract() == 0.0 && float.abs() < 9.0e15)
                    .map(|float| float as i128)
            })
        });
        let Some(integer) = integer else {
            self.refuse(path, "Invalid input: expected int, received number");
            return 1;
        };
        if integer <= 0 {
            self.note(path, "Too small: expected number to be >0");
            return 1;
        }
        let integer = u64::try_from(integer).unwrap_or(u64::MAX);
        if let Some(max) = max
            && integer > max
        {
            self.note(path, format!("Too big: expected number to be <={max}"));
        }
        integer
    }

    fn optional_positive(&mut self, value: Option<&Value>, path: &str, max: u64) -> Option<u64> {
        value.map(|value| self.positive(Some(value), path, Some(max)))
    }

    fn boolean(&mut self, value: Option<&Value>, path: &str) -> bool {
        match value {
            Some(Value::Bool(flag)) => *flag,
            other => {
                self.expected(path, "boolean", other);
                false
            }
        }
    }

    /// `z.enum([...])`: any value outside the options, a wrong type included, is one issue.
    fn choice(
        &mut self,
        value: Option<&Value>,
        path: &str,
        options: &[&'static str],
    ) -> &'static str {
        let found = value
            .and_then(Value::as_str)
            .and_then(|text| options.iter().copied().find(|option| *option == text));
        match found {
            Some(option) => option,
            None => {
                self.refuse(path, one_of(options));
                options[0]
            }
        }
    }

    fn optional_choice(
        &mut self,
        value: Option<&Value>,
        path: &str,
        options: &[&'static str],
    ) -> Option<&'static str> {
        value.map(|value| self.choice(Some(value), path, options))
    }

    /// The discriminator of a `z.discriminatedUnion`: the object, and which alternative it names.
    fn variant<'a>(
        &mut self,
        value: Option<&'a Value>,
        path: &str,
        discriminator: &str,
        options: &[&'static str],
    ) -> Option<(&'a Map<String, Value>, &'static str)> {
        let map = self.object(value, path)?;
        let found = map
            .get(discriminator)
            .and_then(Value::as_str)
            .and_then(|text| options.iter().copied().find(|option| *option == text));
        match found {
            Some(option) => Some((map, option)),
            None => {
                self.refuse(&join(path, discriminator), "Invalid input");
                None
            }
        }
    }

    fn repo(&mut self, value: Option<&Value>, path: &str) -> RepoRef {
        let Some(map) = self.object(value, path) else {
            return RepoRef::new("?", "?");
        };
        let host = self.trimmed(map.get("host"), &join(path, "host"));
        let repo_path = self.trimmed(map.get("path"), &join(path, "path"));
        RepoRef::new(host, repo_path)
    }

    fn item(&mut self, value: Option<&Value>, path: &str) -> ItemRef {
        let Some(map) = self.object(value, path) else {
            return ItemRef::new(RepoRef::new("?", "?"), 1);
        };
        let repo = self.repo(map.get("repo"), &join(path, "repo"));
        let number = self.positive(map.get("number"), &join(path, "number"), None);
        ItemRef::new(repo, number)
    }

    fn subject(&mut self, value: Option<&Value>, path: &str) -> SubjectRef {
        let placeholder = || SubjectRef::issue(RepoRef::new("?", "?"), 1);
        let Some((map, kind)) = self.variant(value, path, "kind", &["issue", "pr"]) else {
            return placeholder();
        };
        let item = self.item(map.get("ref"), &join(path, "ref"));
        SubjectRef {
            kind: if kind == "pr" {
                SubjectKind::Pr
            } else {
                SubjectKind::Issue
            },
            item,
        }
    }

    /// A marker: one non-empty line. `what` names it in the message.
    fn one_line(&mut self, value: Option<&Value>, path: &str, what: &str) -> String {
        let Some(text) = self.string(value, path) else {
            return "?".to_owned();
        };
        if text.is_empty() {
            self.note(path, "Too small: expected string to have >=1 characters");
        }
        if text.contains(['\r', '\n']) {
            self.note(path, format!("{what} must be one line"));
        }
        text
    }

    /// `z.iso.datetime({ offset: true })`.
    fn datetime(&mut self, value: Option<&Value>, path: &str) -> String {
        let Some(text) = self.string(value, path) else {
            return "1970-01-01T00:00:00Z".to_owned();
        };
        if !is_iso_datetime(&text) {
            self.note(path, "Invalid ISO datetime");
        }
        text
    }

    /// Whether any issue so far stops an object-level rule from running.
    fn aborted(&self) -> bool {
        self.issues.iter().any(|issue| issue.aborting)
    }

    fn finish<T>(self, value: T) -> Result<T, InvalidRequest> {
        if self.issues.is_empty() {
            Ok(value)
        } else {
            Err(InvalidRequest {
                issues: self.issues,
            })
        }
    }
}

fn digits(text: &str, count: usize) -> Option<u32> {
    (text.len() == count && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// Whether `text` is an RFC 3339 date-time as zod's `iso.datetime({ offset: true })` reads
/// one: a real calendar date, `T`, `HH:MM` with optional seconds and fraction, then `Z` or a
/// `+HH:MM` offset.
pub(crate) fn is_iso_datetime(text: &str) -> bool {
    let Some((date, time)) = text.split_once('T') else {
        return false;
    };
    let date_parts: Vec<&str> = date.split('-').collect();
    let [year, month, day] = date_parts.as_slice() else {
        return false;
    };
    let (Some(year), Some(month), Some(day)) = (digits(year, 4), digits(month, 2), digits(day, 2))
    else {
        return false;
    };
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    if day == 0 || day > days {
        return false;
    }
    let (clock, offset_ok) = if let Some(clock) = time.strip_suffix('Z') {
        (clock, true)
    } else if let Some(sign) = time.rfind(['+', '-']) {
        let offset = &time[sign + 1..];
        let valid = offset.split_once(':').is_some_and(|(hours, minutes)| {
            digits(hours, 2).is_some_and(|hours| hours <= 23)
                && digits(minutes, 2).is_some_and(|minutes| minutes <= 59)
        });
        (&time[..sign], valid)
    } else {
        return false;
    };
    if !offset_ok {
        return false;
    }
    let (clock, fraction) = match clock.split_once('.') {
        Some((clock, fraction)) => (clock, Some(fraction)),
        None => (clock, None),
    };
    let parts: Vec<&str> = clock.split(':').collect();
    let in_range = |text: &str, max: u32| digits(text, 2).is_some_and(|value| value <= max);
    let clock_ok = match parts.as_slice() {
        [hours, minutes] => fraction.is_none() && in_range(hours, 23) && in_range(minutes, 59),
        [hours, minutes, seconds] => {
            in_range(hours, 23) && in_range(minutes, 59) && in_range(seconds, 59)
        }
        _ => false,
    };
    clock_ok
        && fraction.is_none_or(|fraction| {
            !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn is_review_key(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

fn is_repo_path(text: &str) -> bool {
    text.split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// Whether Legacy 0.18 knows `op` as a forge operation or CLI subcommand, served here or not.
pub fn is_known_operation(op: &str) -> bool {
    OPERATIONS.contains(&op) || NOT_PORTED.contains(&op) || op == "check"
}

/// Read the `--data` object of one operation. `op` must be one of [`OPERATIONS`]; any other
/// name is refused as Legacy refuses an unknown operation, with `op: Invalid input`.
pub fn parse_request(op: &str, data: &Map<String, Value>) -> Result<ForgeRequest, InvalidRequest> {
    let mut r = Reader::default();
    let get = |key: &str| data.get(key);
    let request = match op {
        "resolve" => {
            let remote = match get("remote") {
                Some(Value::Null) => None,
                other => r.string(other, "remote"),
            };
            let web = match get("web") {
                None => false,
                Some(Value::Bool(true)) => true,
                Some(_) => {
                    r.refuse("web", "Invalid input: expected true");
                    false
                }
            };
            ForgeRequest::Resolve { remote, web }
        }
        "checks.state" => ForgeRequest::ChecksState {
            item: r.item(get("ref"), "ref"),
            revision: r.optional_trimmed(get("revision"), "revision"),
        },
        "checks.commit" => {
            let repo = r.repo(get("repo"), "repo");
            let at = match r.variant(get("at"), "at", "kind", &["revision", "default_branch"]) {
                Some((map, "revision")) => CommitSelector::Revision {
                    revision: r.trimmed(map.get("revision"), "at.revision"),
                },
                _ => CommitSelector::DefaultBranch,
            };
            ForgeRequest::ChecksCommit { repo, at }
        }
        "checks.logs" => {
            let repo = r.repo(get("repo"), "repo");
            let unit = match r.object(get("unit"), "unit") {
                Some(map) => {
                    let kind = r.choice(map.get("kind"), "unit.kind", &["check", "commit_status"]);
                    CheckUnit {
                        kind: if kind == "check" {
                            CheckUnitKind::Check
                        } else {
                            CheckUnitKind::CommitStatus
                        },
                        id: r.text(map.get("id"), "unit.id"),
                        name: r.text(map.get("name"), "unit.name"),
                    }
                }
                None => CheckUnit {
                    kind: CheckUnitKind::Check,
                    id: "?".to_owned(),
                    name: "?".to_owned(),
                },
            };
            ForgeRequest::ChecksLogs {
                repo,
                unit,
                max_bytes: r.optional_positive(get("maxBytes"), "maxBytes", CHECKS_LOGS_MAX_BYTES),
            }
        }
        "workitem.view" => ForgeRequest::WorkItemView {
            item: r.item(get("ref"), "ref"),
        },
        "pr.view" => {
            let selector = match r.variant(get("selector"), "selector", "kind", &["number", "head"])
            {
                Some((map, "head")) => PrSelector::Head {
                    repo: r.repo(map.get("repo"), "selector.repo"),
                    head_repo: r.repo(map.get("headRepo"), "selector.headRepo"),
                    head: r.text(map.get("head"), "selector.head"),
                    base: r.optional_text(map.get("base"), "selector.base"),
                    state: r
                        .optional_choice(map.get("state"), "selector.state", &["open", "any"])
                        .map(|state| {
                            if state == "any" {
                                HeadState::Any
                            } else {
                                HeadState::Open
                            }
                        }),
                },
                Some((map, _)) => PrSelector::Number {
                    item: r.item(map.get("ref"), "selector.ref"),
                },
                None => PrSelector::Number {
                    item: ItemRef::new(RepoRef::new("?", "?"), 1),
                },
            };
            ForgeRequest::PrView { selector }
        }
        "pr.reviews" => ForgeRequest::PrReviews {
            item: r.item(get("ref"), "ref"),
        },
        "pr.threads" => ForgeRequest::PrThreads {
            item: r.item(get("ref"), "ref"),
        },
        "pr.merge-state" => ForgeRequest::PrMergeState {
            item: r.item(get("ref"), "ref"),
        },
        "pr.files" => ForgeRequest::PrFiles {
            item: r.item(get("ref"), "ref"),
        },
        "pr.ready" => ForgeRequest::PrReady {
            item: r.item(get("ref"), "ref"),
        },
        "pr.close" => ForgeRequest::PrClose {
            item: r.item(get("ref"), "ref"),
        },
        "workitem.list" => ForgeRequest::WorkItemList {
            repo: r.repo(get("repo"), "repo"),
            label: r.text(get("label"), "label"),
        },
        "workitem.label.added" => ForgeRequest::WorkItemLabelAdded {
            subject: r.subject(get("subject"), "subject"),
            name: r.text(get("name"), "name"),
        },
        "workitem.search" => ForgeRequest::WorkItemSearch {
            repo: r.repo(get("repo"), "repo"),
            text: r.trimmed(get("text"), "text"),
            kind: r
                .optional_choice(get("kind"), "kind", &["issue", "pr"])
                .map(|kind| {
                    if kind == "pr" {
                        SubjectKind::Pr
                    } else {
                        SubjectKind::Issue
                    }
                }),
            state: r
                .optional_choice(get("state"), "state", &["open", "closed", "any"])
                .map(|state| match state {
                    "closed" => SearchState::Closed,
                    "any" => SearchState::Any,
                    _ => SearchState::Open,
                }),
            limit: r.optional_positive(get("limit"), "limit", WORKITEM_SEARCH_MAX_LIMIT),
        },
        "workitem.comments" => ForgeRequest::WorkItemComments {
            subject: r.subject(get("subject"), "subject"),
        },
        "actor.self" => ForgeRequest::ActorSelf {
            repo: r.repo(get("repo"), "repo"),
        },
        "repo.overview" => ForgeRequest::RepoOverview {
            repo: r.repo(get("repo"), "repo"),
            since: r.datetime(get("since"), "since"),
            limit: r.optional_positive(get("limit"), "limit", REPO_OVERVIEW_MAX_LIMIT),
        },
        "pr.merge" => {
            let item = r.item(get("ref"), "ref");
            let method = r.choice(get("method"), "method", &["merge", "squash"]);
            let conditions = match r.object(get("conditions"), "conditions") {
                Some(map) => {
                    let conditions = MergeConditions {
                        head: Some(r.trimmed(map.get("head"), "conditions.head")),
                        base: r.optional_trimmed(map.get("base"), "conditions.base"),
                        tree: r.optional_trimmed(map.get("tree"), "conditions.tree"),
                    };
                    let unknown: Vec<String> = map
                        .keys()
                        .filter(|key| !matches!(key.as_str(), "head" | "base" | "tree"))
                        .map(|key| format!("\"{key}\""))
                        .collect();
                    if !unknown.is_empty() {
                        let plural = if unknown.len() > 1 { "s" } else { "" };
                        r.refuse(
                            "conditions",
                            format!("Unrecognized key{plural}: {}", unknown.join(", ")),
                        );
                    }
                    conditions
                }
                None => MergeConditions::default(),
            };
            ForgeRequest::PrMerge {
                item,
                method: if method == "squash" {
                    MergeMethod::Squash
                } else {
                    MergeMethod::Merge
                },
                conditions,
            }
        }
        "pr.create" => ForgeRequest::PrCreate {
            repo: r.repo(get("repo"), "repo"),
            head_repo: r.repo(get("headRepo"), "headRepo"),
            head: r.text(get("head"), "head"),
            head_revision: r.trimmed(get("headRevision"), "headRevision"),
            base: r.text(get("base"), "base"),
            title: r.text(get("title"), "title"),
            body: r.string(get("body"), "body").unwrap_or_default(),
            draft: r.boolean(get("draft"), "draft"),
        },
        "workitem.comment.upsert" => ForgeRequest::WorkItemCommentUpsert {
            subject: r.subject(get("subject"), "subject"),
            marker: r.one_line(get("marker"), "marker", "comment marker"),
            body: r.text(get("body"), "body"),
        },
        "workitem.create" => {
            let repo = r.repo(get("repo"), "repo");
            let title = r.text(get("title"), "title");
            let body = r.text(get("body"), "body");
            let marker = r.one_line(get("marker"), "marker", "marker");
            // An object-level rule runs only when every field has its type.
            if !r.aborted() && first_line(&body) != marker {
                r.note("", "body must begin with the exact marker");
            }
            ForgeRequest::WorkItemCreate {
                repo,
                title,
                body,
                marker,
            }
        }
        "workitem.close" => {
            let item = r.item(get("ref"), "ref");
            let reason = r.choice(
                get("reason"),
                "reason",
                &["completed", "not_planned", "duplicate"],
            );
            ForgeRequest::WorkItemClose {
                item,
                reason: match reason {
                    "not_planned" => CloseReason::NotPlanned,
                    "duplicate" => CloseReason::Duplicate,
                    _ => CloseReason::Completed,
                },
            }
        }
        "workitem.label.add" => ForgeRequest::WorkItemLabelAdd {
            subject: r.subject(get("subject"), "subject"),
            name: r.text(get("name"), "name"),
        },
        "workitem.label.remove" => ForgeRequest::WorkItemLabelRemove {
            subject: r.subject(get("subject"), "subject"),
            name: r.text(get("name"), "name"),
        },
        "workitem.assignee.add" => ForgeRequest::WorkItemAssigneeAdd {
            item: r.item(get("ref"), "ref"),
            login: r.text(get("login"), "login"),
        },
        "pr.review.submit" => {
            let item = r.item(get("ref"), "ref");
            let commit = r.trimmed(get("commit"), "commit");
            // A key of the wrong type is one issue: its pattern is not checked as well.
            let key = r.string(get("key"), "key").unwrap_or_default();
            if get("key").is_some_and(Value::is_string) && !is_review_key(&key) {
                r.note(
                    "key",
                    format!("Invalid string: must match pattern {REVIEW_KEY_PATTERN}"),
                );
            }
            let summary = r.text(get("summary"), "summary");
            let mut comments = Vec::new();
            match get("comments") {
                Some(Value::Array(entries)) => {
                    for (index, entry) in entries.iter().enumerate() {
                        let at = format!("comments.{index}");
                        let Some(map) = r.object(Some(entry), &at) else {
                            continue;
                        };
                        let path_at = join(&at, "path");
                        let path = r.text(map.get("path"), &path_at);
                        if map.get("path").is_some_and(Value::is_string) && !is_repo_path(&path) {
                            r.note(
                                &path_at,
                                "path must be repository-relative with no empty, . or .. segments",
                            );
                        }
                        comments.push(ReviewComment {
                            path,
                            line: r.positive(map.get("line"), &join(&at, "line"), None),
                            body: r.text(map.get("body"), &join(&at, "body")),
                        });
                    }
                }
                other => r.expected("comments", "array", other),
            }
            ForgeRequest::PrReviewSubmit {
                item,
                commit,
                key,
                summary,
                comments,
            }
        }
        "attachment.put" => {
            let repo = r.repo(get("repo"), "repo");
            let content_type = r.choice(
                get("contentType"),
                "contentType",
                &["image/png", "image/jpeg", "image/gif", "image/webp"],
            );
            let content = r.string(get("content"), "content");
            if let Some(content) = &content {
                if !b64::is_base64(content) {
                    r.note("content", "content must be base64");
                }
                let bytes = b64::decoded_len(content);
                if bytes == 0 || bytes > ATTACHMENT_MAX_BYTES {
                    r.note(
                        "content",
                        format!(
                            "content must decode to between 1 byte and {ATTACHMENT_MAX_BYTES} bytes"
                        ),
                    );
                }
            }
            ForgeRequest::AttachmentPut {
                repo,
                content_type: content_type.to_owned(),
                content: content.unwrap_or_default(),
            }
        }
        _ => {
            r.refuse("op", "Invalid input");
            ForgeRequest::Resolve {
                remote: None,
                web: false,
            }
        }
    };
    r.finish(request)
}

/// The first line of a body, as `body.split(/\r?\n/, 1)[0]` reads it.
pub(crate) fn first_line(body: &str) -> &str {
    let line = body.split('\n').next().unwrap_or("");
    line.strip_suffix('\r').unwrap_or(line)
}

/// Read the `--data` object of `forge check`. The forge is named by exactly one of `host`,
/// `remote` or `repo`; a request no alternative admits is named by the one it came closest to.
pub fn parse_check(data: &Map<String, Value>) -> Result<CheckRequest, InvalidRequest> {
    let mut best: Option<Vec<Issue>> = None;
    for alternative in ["host", "remote", "repo"] {
        let mut r = Reader::default();
        let mut operations = Vec::new();
        match data.get("operations") {
            Some(Value::Array(entries)) => {
                for (index, entry) in entries.iter().enumerate() {
                    operations.push(r.text(Some(entry), &format!("operations.{index}")));
                }
            }
            other => r.expected("operations", "array", other),
        }
        let target = match alternative {
            "repo" => CheckTarget::Repo(r.repo(data.get("repo"), "repo")),
            name => {
                // An absent name is told the rule, any other mismatch what was expected.
                let text = match data.get(name) {
                    None => {
                        r.refuse(name, NAMED_ONCE);
                        String::new()
                    }
                    Some(value) => r.trimmed(Some(value), name),
                };
                if name == "host" {
                    CheckTarget::Host(text)
                } else {
                    CheckTarget::Remote(text)
                }
            }
        };
        for other in ["host", "remote", "repo"] {
            if other != alternative && data.contains_key(other) {
                r.refuse(other, NAMED_ONCE);
            }
        }
        if r.issues.is_empty() {
            return Ok(CheckRequest { operations, target });
        }
        // The first alternative wins a tie, as the reference's reduce keeps the earlier one.
        if best
            .as_ref()
            .is_none_or(|issues| r.issues.len() < issues.len())
        {
            best = Some(r.issues);
        }
    }
    Err(InvalidRequest {
        issues: best.unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(op: &str, data: Value) -> Result<ForgeRequest, String> {
        let map = data.as_object().cloned().unwrap_or_default();
        parse_request(op, &map).map_err(|invalid| invalid.fields())
    }

    fn check(data: Value) -> Result<CheckRequest, String> {
        let map = data.as_object().cloned().unwrap_or_default();
        parse_check(&map).map_err(|invalid| invalid.fields())
    }

    fn repo() -> Value {
        json!({ "host": "github.com", "path": "acme/widgets" })
    }

    #[test]
    fn reads_a_request_and_trims_what_the_schema_trims() {
        let request = parse(
            "pr.view",
            json!({ "selector": { "kind": "number", "ref": { "repo": { "host": " github.com ", "path": "acme/widgets" }, "number": 7 } } }),
        );
        assert_eq!(
            request,
            Ok(ForgeRequest::PrView {
                selector: PrSelector::Number {
                    item: ItemRef::new(RepoRef::new("github.com", "acme/widgets"), 7)
                }
            })
        );
        let searched = parse(
            "workitem.search",
            json!({ "repo": repo(), "text": "  flaky test  ", "limit": 5.0 }),
        );
        assert_eq!(
            searched,
            Ok(ForgeRequest::WorkItemSearch {
                repo: RepoRef::new("github.com", "acme/widgets"),
                text: "flaky test".to_owned(),
                kind: None,
                state: None,
                limit: Some(5),
            })
        );
    }

    #[test]
    fn names_missing_fields_in_schema_order() {
        assert_eq!(
            parse("workitem.view", json!({})),
            Err("ref: Invalid input: expected object, received undefined".to_owned())
        );
        assert_eq!(
            parse("workitem.view", json!({ "ref": { "repo": { "host": "github.com" }, "number": "7" } })),
            Err("ref.repo.path: Invalid input: expected string, received undefined; ref.number: Invalid input: expected number, received string".to_owned())
        );
        assert_eq!(
            parse("workitem.list", json!({ "repo": repo(), "label": "" })),
            Err("label: Too small: expected string to have >=1 characters".to_owned())
        );
        assert_eq!(
            parse(
                "workitem.view",
                json!({ "ref": { "repo": repo(), "number": 0 } })
            ),
            Err("ref.number: Too small: expected number to be >0".to_owned())
        );
        assert_eq!(
            parse(
                "workitem.view",
                json!({ "ref": { "repo": repo(), "number": 1.5 } })
            ),
            Err("ref.number: Invalid input: expected int, received number".to_owned())
        );
    }

    #[test]
    fn names_unions_enums_and_strict_objects() {
        assert_eq!(
            parse("unknown.op", json!({})),
            Err("op: Invalid input".to_owned())
        );
        assert_eq!(
            parse("pr.view", json!({ "selector": { "kind": "branch" } })),
            Err("selector.kind: Invalid input".to_owned())
        );
        assert_eq!(
            parse(
                "workitem.comments",
                json!({ "subject": { "ref": { "repo": repo(), "number": 1 } } })
            ),
            Err("subject.kind: Invalid input".to_owned())
        );
        assert_eq!(
            parse(
                "pr.merge",
                json!({ "ref": { "repo": repo(), "number": 1 }, "method": "rebase", "conditions": { "head": "abc", "sha": "x", "when": "y" } })
            ),
            Err("method: Invalid option: expected one of \"merge\"|\"squash\"; conditions: Unrecognized keys: \"sha\", \"when\"".to_owned())
        );
        assert_eq!(
            parse(
                "pr.merge",
                json!({ "ref": { "repo": repo(), "number": 1 }, "method": "merge", "conditions": {} })
            ),
            Err("conditions.head: Invalid input: expected string, received undefined".to_owned())
        );
        assert_eq!(
            parse("resolve", json!({ "remote": "x", "web": false })),
            Err("web: Invalid input: expected true".to_owned())
        );
        assert_eq!(
            parse("resolve", json!({})),
            Err("remote: Invalid input: expected string, received undefined".to_owned())
        );
        assert_eq!(
            parse("resolve", json!({ "remote": null })),
            Ok(ForgeRequest::Resolve {
                remote: None,
                web: false
            })
        );
        assert_eq!(
            parse(
                "workitem.search",
                json!({ "repo": repo(), "text": "x", "limit": 101 })
            ),
            Err("limit: Too big: expected number to be <=100".to_owned())
        );
        assert_eq!(
            parse(
                "repo.overview",
                json!({ "repo": repo(), "since": "yesterday" })
            ),
            Err("since: Invalid ISO datetime".to_owned())
        );
    }

    #[test]
    fn applies_the_custom_rules() {
        let subject = json!({ "kind": "issue", "ref": { "repo": repo(), "number": 3 } });
        assert_eq!(
            parse(
                "workitem.comment.upsert",
                json!({ "subject": subject, "marker": "<!-- a -->\nb", "body": "x" })
            ),
            Err("marker: comment marker must be one line".to_owned())
        );
        assert_eq!(
            parse(
                "workitem.create",
                json!({ "repo": repo(), "title": "t", "body": "hello", "marker": "<!-- m -->" })
            ),
            Err("(request): body must begin with the exact marker".to_owned())
        );
        assert!(
            parse(
                "workitem.create",
                json!({ "repo": repo(), "title": "t", "body": "<!-- m -->\r\nhello", "marker": "<!-- m -->" })
            )
            .is_ok()
        );
        // A missing field is a type mismatch, so the object-level rule does not run.
        assert_eq!(
            parse(
                "workitem.create",
                json!({ "repo": repo(), "body": "hello", "marker": "m" })
            ),
            Err("title: Invalid input: expected string, received undefined".to_owned())
        );
        assert_eq!(
            parse(
                "pr.review.submit",
                json!({ "ref": { "repo": repo(), "number": 1 }, "commit": "abc", "key": "run 1", "summary": "s",
                        "comments": [{ "path": "src/../x", "line": 0, "body": "" }] })
            ),
            Err("key: Invalid string: must match pattern /^[A-Za-z0-9._:-]{1,128}$/; comments.0.path: path must be repository-relative with no empty, . or .. segments; comments.0.line: Too small: expected number to be >0; comments.0.body: Too small: expected string to have >=1 characters".to_owned())
        );
        assert_eq!(
            parse("attachment.put", json!({ "repo": repo(), "contentType": "image/svg+xml", "content": "" })),
            Err("contentType: Invalid option: expected one of \"image/png\"|\"image/jpeg\"|\"image/gif\"|\"image/webp\"; content: content must decode to between 1 byte and 5242880 bytes".to_owned())
        );
        assert_eq!(
            parse(
                "attachment.put",
                json!({ "repo": repo(), "contentType": "image/png", "content": "@@@@" })
            ),
            Err("content: content must be base64".to_owned())
        );
    }

    #[test]
    fn counts_the_fields_past_the_sixth() {
        let message = parse("pr.create", json!({})).err().unwrap_or_default();
        assert_eq!(
            message,
            "repo: Invalid input: expected object, received undefined; headRepo: Invalid input: expected object, received undefined; head: Invalid input: expected string, received undefined; headRevision: Invalid input: expected string, received undefined; base: Invalid input: expected string, received undefined; title: Invalid input: expected string, received undefined; and 2 more"
        );
    }

    #[test]
    fn reads_iso_datetimes_as_zod_does() {
        for valid in [
            "2026-12-14T08:00:00Z",
            "2026-12-14T08:00Z",
            "2026-12-14T08:00:00.123Z",
            "2026-12-14T08:00:00+01:00",
            "2024-02-29T23:59:59-05:30",
        ] {
            assert!(is_iso_datetime(valid), "{valid}");
        }
        for invalid in [
            "2026-12-14",
            "2026-12-14T08:00:00",
            "2026-02-29T08:00:00Z",
            "2026-13-01T08:00:00Z",
            "2026-12-14T24:00:00Z",
            "2026-12-14 08:00:00Z",
            "2026-12-14T08:00:00+0100",
            "2026-12-14T08:00:00.Z",
        ] {
            assert!(!is_iso_datetime(invalid), "{invalid}");
        }
    }

    #[test]
    fn check_names_the_forge_exactly_once() {
        assert_eq!(
            check(json!({ "operations": ["pr.view"], "host": "github.com" })),
            Ok(CheckRequest {
                operations: vec!["pr.view".to_owned()],
                target: CheckTarget::Host("github.com".to_owned())
            })
        );
        assert_eq!(
            check(json!({ "operations": [], "repo": repo() })),
            Ok(CheckRequest {
                operations: vec![],
                target: CheckTarget::Repo(RepoRef::new("github.com", "acme/widgets"))
            })
        );
        assert_eq!(
            check(json!({ "operations": ["pr.view"] })),
            Err("host: name the forge by exactly one of host, remote or repo".to_owned())
        );
        assert_eq!(
            check(json!({ "operations": ["pr.view"], "host": "github.com", "repo": repo() })),
            Err("repo: name the forge by exactly one of host, remote or repo".to_owned())
        );
        assert_eq!(
            check(json!({ "host": "github.com" })),
            Err("operations: Invalid input: expected array, received undefined".to_owned())
        );
    }
}
