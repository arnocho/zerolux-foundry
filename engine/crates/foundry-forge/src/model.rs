use serde::{Deserialize, Serialize};

fn is_false(value: &bool) -> bool {
    !*value
}

/// A repository on a forge: `host` as the forge is reached, `path` as `owner/name`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepoRef {
    /// The forge's host, `github.com` for GitHub.
    pub host: String,
    /// `owner/name`, in the case the caller wrote it.
    pub path: String,
}

impl RepoRef {
    /// A repository by host and `owner/name` path.
    pub fn new(host: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            path: path.into(),
        }
    }

    /// Whether both name the same repository: hosts and paths compare without case, as GitHub
    /// treats them.
    pub fn same(&self, other: &RepoRef) -> bool {
        self.host.trim().eq_ignore_ascii_case(other.host.trim())
            && self.path.eq_ignore_ascii_case(&other.path)
    }
}

/// An issue or a pull request by number. GitHub numbers both in one sequence per repository.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ItemRef {
    /// The repository the item belongs to.
    pub repo: RepoRef,
    /// The item's number, positive.
    pub number: u64,
}

impl ItemRef {
    /// An item by repository and number.
    pub fn new(repo: RepoRef, number: u64) -> Self {
        Self { repo, number }
    }
}

/// Whether a subject is an issue or a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubjectKind {
    /// A GitHub issue.
    Issue,
    /// A GitHub pull request.
    Pr,
}

impl SubjectKind {
    /// The kind as the wire and the pack's bindings spell it: `issue` or `pr`.
    pub fn as_str(self) -> &'static str {
        match self {
            SubjectKind::Issue => "issue",
            SubjectKind::Pr => "pr",
        }
    }
}

/// An issue or a pull request named with its kind, so a write never lands on the other one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SubjectRef {
    /// What the caller says the item is; an operation proves it before acting.
    pub kind: SubjectKind,
    /// The item.
    #[serde(rename = "ref")]
    pub item: ItemRef,
}

impl SubjectRef {
    /// The issue `number` of `repo`.
    pub fn issue(repo: RepoRef, number: u64) -> Self {
        Self {
            kind: SubjectKind::Issue,
            item: ItemRef::new(repo, number),
        }
    }

    /// The pull request `number` of `repo`.
    pub fn pr(repo: RepoRef, number: u64) -> Self {
        Self {
            kind: SubjectKind::Pr,
            item: ItemRef::new(repo, number),
        }
    }
}

/// The kind of a forge account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountType {
    /// A person's account.
    User,
    /// An app or bot account.
    Bot,
    /// An organization.
    Organization,
}

/// A forge account as an author, a labeller or the account a token acts as.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Actor {
    /// The forge host the account lives on.
    pub host: String,
    /// The account's stable id, as a string. It survives a rename; the login does not.
    pub id: String,
    /// The login, when the forge gives one.
    pub login: Option<String>,
    /// The account's kind; `None` when the forge does not say or names another kind.
    #[serde(rename = "type")]
    pub account_type: Option<AccountType>,
}

/// Whether an issue is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemState {
    /// Open.
    Open,
    /// Closed. A merged pull request read as a work item is `closed`.
    Closed,
}

/// The state of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrState {
    /// Open, draft or ready.
    Open,
    /// Closed without a merge.
    Closed,
    /// Merged.
    Merged,
}

/// An issue or a pull request as an operation observed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubjectRecord {
    /// The item.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// What GitHub says the item is.
    pub kind: SubjectKind,
    /// The item's web URL.
    pub url: String,
    /// Open or closed.
    pub state: ItemState,
}

/// A pull request's identity and branch facts. Branch names and commit ids stay separate facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrRecord {
    /// The repository the pull request targets.
    pub repo: RepoRef,
    /// The pull request's number.
    pub number: u64,
    /// The record's schema version, always 1.
    #[serde(rename = "schemaVersion")]
    pub schema_version: u8,
    /// The web URL.
    pub url: String,
    /// The head branch name.
    pub head: String,
    /// The base branch name.
    pub base: String,
    /// Whether it is a draft.
    pub is_draft: bool,
    /// Open, closed or merged.
    pub state: PrState,
    /// The repository the head branch lives in; `None` when that repository is gone.
    pub head_repo: Option<RepoRef>,
    /// The head commit.
    pub head_revision: Option<String>,
    /// The base commit GitHub recorded.
    pub base_revision: Option<String>,
    /// Whether maintainers may push to the head branch.
    pub maintainer_can_modify: Option<bool>,
}

impl PrRecord {
    /// The pull request as an item reference.
    pub fn item(&self) -> ItemRef {
        ItemRef::new(self.repo.clone(), self.number)
    }
}

/// The marked comment an operation wrote or found, by identity and digest, never by text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentRecord {
    /// The item the comment is on.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// The comment's id.
    pub id: String,
    /// The comment's web URL.
    pub url: String,
    /// sha256 of the comment body, hex.
    #[serde(rename = "bodyDigest")]
    pub body_digest: String,
}

/// The implementation that served an operation. Legacy names its forge plugin here; the engine
/// answers as that plugin so a script that reads the field sees the same value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginIdentity {
    /// Always `github`.
    pub name: String,
    /// Always `1`, the protocol version the original bundled GitHub plugin reports.
    pub version: String,
}

impl PluginIdentity {
    /// The identity every GitHub operation answers with.
    pub fn github() -> Self {
        Self {
            name: "github".to_owned(),
            version: "1".to_owned(),
        }
    }
}

/// The issue or pull request a web URL names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedSubject {
    /// Issue or pull request.
    pub kind: SubjectKind,
    /// Its number.
    pub number: u64,
}

/// What `resolve` says of a remote or a web URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Resolution {
    /// The remote names no forge this engine serves.
    None {
        /// Always `none`.
        forge: String,
    },
    /// The remote names a GitHub repository.
    Resolved {
        /// Always `github`.
        forge: String,
        /// The repository.
        repo: RepoRef,
        /// Who answered.
        plugin: PluginIdentity,
        /// The issue or pull request, only for a `web` request.
        #[serde(skip_serializing_if = "Option::is_none")]
        subject: Option<ResolvedSubject>,
    },
}

impl Resolution {
    /// The answer for a remote that names no forge.
    pub fn none() -> Self {
        Resolution::None {
            forge: "none".to_owned(),
        }
    }

    /// The repository, when the remote resolved.
    pub fn repo(&self) -> Option<&RepoRef> {
        match self {
            Resolution::None { .. } => None,
            Resolution::Resolved { repo, .. } => Some(repo),
        }
    }

    /// The issue or pull request a `web` resolve named.
    pub fn subject(&self) -> Option<&ResolvedSubject> {
        match self {
            Resolution::None { .. } => None,
            Resolution::Resolved { subject, .. } => subject.as_ref(),
        }
    }
}

/// `workitem.view`: an issue or pull request with its title, body, labels and author.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkItemView {
    /// The item.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// Issue or pull request.
    pub kind: SubjectKind,
    /// The web URL.
    pub url: String,
    /// Open or closed.
    pub state: ItemState,
    /// The title.
    pub title: String,
    /// The body, empty when GitHub has none.
    pub body: String,
    /// The label names on the item.
    pub labels: Vec<String>,
    /// The author. The outer `None` means GitHub's answer carried no author field; `Some(None)`
    /// means GitHub says the item has no author.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<Option<Actor>>,
}

/// When a pull request was opened, merged and closed, as GitHub reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrTimestamps {
    /// When it was opened.
    pub created_at: String,
    /// When it merged.
    pub merged_at: Option<String>,
    /// When it closed; GitHub sets it for a merged pull request too.
    pub closed_at: Option<String>,
}

/// `pr.view`: a pull request with its title, body, author, times and merge commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrView {
    /// Identity and branch facts.
    pub pr: PrRecord,
    /// The title.
    pub title: String,
    /// The body, empty when GitHub has none.
    pub body: String,
    /// The author, with the same two levels as [`WorkItemView::author`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<Option<Actor>>,
    /// Opened, merged and closed times.
    pub timestamps: PrTimestamps,
    /// The commit a merged pull request landed as; `None` until it is merged.
    pub merge_commit: Option<String>,
}

/// One open item that carries the listed label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedItem {
    /// The item.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// Issue or pull request.
    pub kind: SubjectKind,
    /// The web URL.
    pub url: String,
    /// Always open: the list reads open items only.
    pub state: ItemState,
    /// GitHub's time of the item's last change. A label added later changes it.
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
}

/// `workitem.list`: the open issues and pull requests that carry one label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkItemList {
    /// The repository listed.
    pub repo: RepoRef,
    /// The label asked for, matched exactly.
    pub label: String,
    /// The items.
    pub items: Vec<ListedItem>,
}

/// The latest add of a label on an item, by GitHub's own label event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LabelAdd {
    /// The id of GitHub's `labeled` event. A remove and re-add has a new id.
    pub id: String,
    /// When the label was added.
    pub at: String,
    /// Who added it; `None` when GitHub's event names nobody.
    pub actor: Option<Actor>,
}

/// `workitem.label.added`: when a label was last added to an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LabelAdded {
    /// The item asked about.
    pub subject: SubjectRef,
    /// The label.
    pub name: String,
    /// The latest add; `None` when GitHub records none.
    pub added: Option<LabelAdd>,
}

/// One match of `workitem.search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchItem {
    /// The item.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// Issue or pull request.
    pub kind: SubjectKind,
    /// The web URL.
    pub url: String,
    /// Open or closed; a merged pull request is `closed`.
    pub state: ItemState,
    /// The title.
    pub title: String,
    /// When it last changed.
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
}

/// `workitem.search`: issues and pull requests that match free text, most recently updated first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchResult {
    /// The repository searched.
    pub repo: RepoRef,
    /// The text searched for.
    pub text: String,
    /// The matches, at most the request's limit.
    pub items: Vec<SearchItem>,
    /// Whether more matched than `items` holds.
    pub truncated: bool,
}

/// One conversation comment on an issue or pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Comment {
    /// The comment's id.
    pub id: String,
    /// The author; `None` when GitHub has none.
    pub author: Option<Actor>,
    /// The web URL.
    pub url: String,
    /// The body, empty when GitHub has none.
    pub body: String,
}

/// `workitem.comments`: every conversation comment on an item, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkItemComments {
    /// The item, with the kind GitHub reports.
    pub workitem: SubjectRecord,
    /// The comments.
    pub comments: Vec<Comment>,
}

/// Whether a `pr.reviews` item is a submitted review or a root review comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewItemKind {
    /// A submitted review.
    Review,
    /// A review comment that opens a thread.
    ReviewComment,
}

/// A submitted review or a root review comment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewItem {
    /// Review or review comment.
    pub kind: ReviewItemKind,
    /// GitHub's id.
    pub id: String,
    /// The author.
    pub author: Option<Actor>,
    /// The commit it was made on.
    pub commit: Option<String>,
    /// GitHub's review state (`APPROVED`, `COMMENTED`, ...); `None` for a comment.
    pub state: Option<String>,
    /// When it was submitted or created.
    #[serde(rename = "createdAt")]
    pub created_at: Option<String>,
    /// The web URL.
    pub url: String,
    /// The body.
    pub body: String,
    /// The key a review was posted with through `pr.review.submit`; on a comment, that of its
    /// review. It tells the engine's own reviews from others; it is not an authenticated identity.
    #[serde(rename = "submitKey", skip_serializing_if = "Option::is_none")]
    pub submit_key: Option<String>,
}

/// `pr.reviews`: submitted reviews, then root review comments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrReviews {
    /// The pull request.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// The reviews and comments.
    pub items: Vec<ReviewItem>,
}

/// One comment of a review thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadComment {
    /// GitHub's node id.
    pub id: String,
    /// The author.
    pub author: Option<Actor>,
    /// When it was written.
    #[serde(rename = "createdAt")]
    pub created_at: String,
    /// The commit it was made on.
    pub commit: Option<String>,
    /// The body.
    pub body: String,
    /// The web URL.
    pub url: String,
}

/// One review thread, with the creation time and commit of the comment that opened it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewThread {
    /// GitHub's node id.
    pub id: String,
    /// When the opening comment was written.
    #[serde(rename = "createdAt")]
    pub created_at: String,
    /// The commit the opening comment was made on.
    pub commit: Option<String>,
    /// Whether the thread is resolved.
    pub resolved: bool,
    /// Whether the diff moved under the thread.
    pub outdated: bool,
    /// The file the thread is on.
    pub path: Option<String>,
    /// The line the thread is on.
    pub line: Option<i64>,
    /// Every comment, oldest first.
    pub comments: Vec<ThreadComment>,
}

/// `pr.threads`: every review thread, read in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrThreads {
    /// The pull request.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// The threads.
    pub threads: Vec<ReviewThread>,
}

/// Whether a pull request merges into its base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mergeable {
    /// It merges cleanly.
    Clean,
    /// It conflicts.
    Conflict,
    /// GitHub has not computed it yet.
    Unknown,
}

/// `pr.merge-state`: how far a pull request is behind its base, and whether it merges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeState {
    /// The pull request.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// The head commit.
    pub head_revision: String,
    /// The base branch.
    pub base_branch: String,
    /// The base branch's current commit.
    pub base_revision: String,
    /// Commits of the base that the head lacks.
    pub behind: u64,
    /// Clean, conflict or unknown.
    pub mergeable: Mergeable,
    /// The commit it landed as; `None` until merged.
    pub merge_commit: Option<String>,
}

/// One file a pull request changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrFile {
    /// The file's path.
    pub path: String,
    /// The path before a rename or copy.
    pub previous_path: Option<String>,
    /// GitHub's status: `added`, `removed`, `modified`, `renamed`, `copied`, `changed`, `unchanged`.
    pub status: String,
    /// The unified diff; `None` for a binary or very large file.
    pub patch: Option<String>,
}

/// `pr.files`: every file a pull request changes, at one head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrFiles {
    /// The pull request.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// The head the patches belong to.
    pub head_revision: String,
    /// The files.
    pub files: Vec<PrFile>,
}

/// `actor.self`: the account the token acts as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActorSelf {
    /// The repository the question was asked for.
    pub repo: RepoRef,
    /// The account; its login is always present.
    pub actor: Actor,
}

/// Whether a check unit is a check run or a commit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckUnitKind {
    /// A check run (GitHub Actions job, or another app's check).
    Check,
    /// A commit status.
    CommitStatus,
}

/// One check run or commit status by identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CheckUnit {
    /// Check run or commit status.
    pub kind: CheckUnitKind,
    /// GitHub's id.
    pub id: String,
    /// The check's name, or the status context.
    pub name: String,
}

/// The combined state of a check or of a set of checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckState {
    /// No check at all (a set only).
    None,
    /// Not finished.
    Pending,
    /// Passed.
    Green,
    /// Failed.
    Red,
    /// Waits on a maintainer's approval.
    Gated,
    /// GitHub reported a state this engine does not classify.
    Unknown,
}

/// The workflow run a check belongs to, which a rerun addresses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RerunGroup {
    /// The workflow run's id.
    pub id: String,
    /// The run attempt.
    pub attempt: u64,
}

/// One check as observed: GitHub's own words and the engine's classification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckObservation {
    /// Which check.
    pub unit: CheckUnit,
    /// GitHub's status word.
    #[serde(rename = "nativeState")]
    pub native_state: String,
    /// `pending`, `running`, `completed` or `unknown`.
    pub phase: String,
    /// GitHub's conclusion word.
    #[serde(rename = "nativeResult")]
    pub native_result: Option<String>,
    /// The conclusion, normalized; `unknown` for a word this engine does not know.
    pub result: Option<String>,
    /// How the check gates.
    pub state: CheckState,
    /// The workflow run to rerun. The outer `None` is a required check that has not reported
    /// yet, which carries no rerun field at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rerun: Option<Option<RerunGroup>>,
}

/// How many checks are in each state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CheckCounts {
    /// All units.
    pub total: u64,
    /// Passed.
    pub green: u64,
    /// Failed.
    pub red: u64,
    /// Not finished.
    pub pending: u64,
    /// Waiting on approval.
    pub gated: u64,
    /// Unclassified.
    pub unknown: u64,
}

/// The state of a set of checks and its counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckSummary {
    /// Red as soon as one failed, then gated, unknown, pending, green; `none` for an empty set.
    pub state: CheckState,
    /// The counts.
    pub counts: CheckCounts,
}

/// A set of checks with its summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckSet {
    /// The checks.
    pub units: Vec<CheckObservation>,
    /// Their summary.
    pub summary: CheckSummary,
}

/// `checks.state`: the checks of a pull request at one commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChecksState {
    /// Every check on the commit.
    pub units: Vec<CheckObservation>,
    /// Their summary.
    pub summary: CheckSummary,
    /// The pull request.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// The commit read.
    pub revision: String,
    /// The checks the base branch requires; `None` when its policy could not be read.
    pub required: Option<CheckSet>,
    /// Why `required` is unknown.
    #[serde(rename = "requiredUnknownReason")]
    pub required_unknown_reason: Option<String>,
    /// Whether a run waits for a maintainer's approval.
    #[serde(rename = "approvalPending")]
    pub approval_pending: bool,
    /// Whether a CI run on the commit has not finished.
    #[serde(rename = "runsPending")]
    pub runs_pending: bool,
}

/// `checks.commit`: the checks on one commit, or on the default branch head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitChecks {
    /// Every check on the commit.
    pub units: Vec<CheckObservation>,
    /// Their summary.
    pub summary: CheckSummary,
    /// The repository.
    pub repo: RepoRef,
    /// The default branch, when the commit was chosen as its head.
    pub branch: Option<String>,
    /// The commit read.
    pub revision: String,
    /// Whether a run waits for a maintainer's approval.
    #[serde(rename = "approvalPending")]
    pub approval_pending: bool,
    /// Whether a CI run on the commit has not finished.
    #[serde(rename = "runsPending")]
    pub runs_pending: bool,
}

/// The end of a check's log, or why there is none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum CheckLog {
    /// The log's last bytes.
    Text {
        /// The text, cut to the requested size on a character boundary.
        text: String,
        /// Whether bytes before `text` were dropped.
        truncated: bool,
        /// The whole log's size.
        #[serde(rename = "totalBytes")]
        total_bytes: u64,
    },
    /// No log.
    None {
        /// `unit_has_no_log` or `log_unavailable`.
        reason: String,
    },
}

/// `checks.logs`: the end of one check unit's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChecksLogs {
    /// The repository.
    pub repo: RepoRef,
    /// The unit asked about.
    pub unit: CheckUnit,
    /// Its log.
    pub log: CheckLog,
}

/// A count with the repository page that lists what was counted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OverviewStat {
    /// How many.
    pub count: u64,
    /// The list's web URL.
    pub url: String,
}

/// The counts of `repo.overview`. A count GitHub could not give is absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct OverviewStats {
    /// Open issues.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issues_open: Option<OverviewStat>,
    /// Open issues with no label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issues_unlabeled: Option<OverviewStat>,
    /// Open issues labelled `bug`; absent when the repository has no such label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issues_bugs: Option<OverviewStat>,
    /// Open issues assigned to the token's account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issues_assigned_to_actor: Option<OverviewStat>,
    /// Open pull requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prs_open: Option<OverviewStat>,
    /// Open draft pull requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prs_draft: Option<OverviewStat>,
    /// Open pull requests that ask the token's account for a review.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prs_review_requested_from_actor: Option<OverviewStat>,
    /// Pull requests merged since the request's time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prs_merged_since: Option<OverviewStat>,
    /// Issues closed since the request's time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issues_closed_since: Option<OverviewStat>,
}

/// One of the newest open items of `repo.overview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OverviewItem {
    /// The item.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// Issue or pull request.
    pub kind: SubjectKind,
    /// The web URL.
    pub url: String,
    /// Always open.
    pub state: ItemState,
    /// The title.
    pub title: String,
    /// When it last changed.
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    /// The author.
    pub author: Option<Actor>,
    /// The label names.
    pub labels: Vec<String>,
    /// Whether a pull request is a draft; absent on an issue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
}

/// A repository's latest release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OverviewRelease {
    /// The tag name.
    pub name: String,
    /// The release's web URL.
    pub url: String,
}

/// The account `repo.overview` counted for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OverviewActor {
    /// Its login.
    pub login: String,
}

/// `repo.overview`: a repository at a glance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoOverview {
    /// The repository.
    pub repo: RepoRef,
    /// The time the "since" counts start at, as requested.
    pub since: String,
    /// The repository's web URL.
    pub url: String,
    /// `owner/name` as GitHub spells it.
    pub name: String,
    /// The description.
    pub description: Option<String>,
    /// Stars.
    pub stars: u64,
    /// Forks.
    pub forks: u64,
    /// The default branch; absent for an empty repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// The latest release.
    pub latest_release: Option<OverviewRelease>,
    /// The token's account; absent for a token with no user account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<OverviewActor>,
    /// The counts.
    pub stats: OverviewStats,
    /// The newest open pull requests.
    pub pull_requests: Vec<OverviewItem>,
    /// The newest open issues.
    pub issues: Vec<OverviewItem>,
}

/// What a mutation addressed: an item, or a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum MutationTarget {
    /// An issue or pull request.
    Item(ItemRef),
    /// A repository.
    Repo(RepoRef),
}

/// The word an applied mutation answers with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AppliedOutcome {
    /// The write was performed, or was already in place, and was read back.
    Applied,
}

/// An applied mutation: what it addressed, whether it changed anything, and what it read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Applied<T> {
    /// What the mutation addressed.
    pub target: MutationTarget,
    /// Always `applied`.
    pub outcome: AppliedOutcome,
    /// `false` when the forge already held the requested state.
    pub changed: bool,
    /// What the read-back observed.
    #[serde(flatten)]
    pub detail: T,
}

impl<T> Applied<T> {
    /// An applied mutation on `target`.
    pub fn new(target: MutationTarget, changed: bool, detail: T) -> Self {
        Self {
            target,
            outcome: AppliedOutcome::Applied,
            changed,
            detail,
        }
    }
}

/// What `workitem.create` read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreatedWorkItem {
    /// The issue.
    pub workitem: SubjectRecord,
    /// sha256 of the body's first line.
    #[serde(rename = "markerDigest")]
    pub marker_digest: String,
    /// sha256 of the title.
    #[serde(rename = "titleDigest")]
    pub title_digest: String,
    /// sha256 of the body.
    #[serde(rename = "bodyDigest")]
    pub body_digest: String,
}

/// What a label add or remove read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LabelChange {
    /// The item.
    pub workitem: SubjectRecord,
    /// The item's complete label set after the write.
    pub labels: Vec<String>,
}

/// What `workitem.assignee.add` read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AssigneeChange {
    /// The issue.
    pub workitem: SubjectRecord,
    /// Every assignee login after the write.
    pub assignees: Vec<String>,
}

/// What `workitem.close` read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClosedWorkItem {
    /// The issue.
    pub workitem: SubjectRecord,
    /// The close reason as read back.
    pub reason: CloseReason,
}

/// What a comment write read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpsertedComment {
    /// The item, with the kind GitHub reports.
    pub workitem: SubjectRecord,
    /// The comment.
    pub comment: CommentRecord,
}

/// A pull request as read back after `pr.create`, `pr.ready` or `pr.close`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppliedPr {
    /// The pull request.
    pub pr: PrRecord,
}

/// The commit a merge landed as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Landed {
    /// The merge commit.
    pub commit: Option<String>,
    /// Its tree.
    pub tree: Option<String>,
    /// Its parents.
    pub parents: Option<Vec<String>>,
}

/// The conditions a merge is pinned to. GitHub enforces `head` only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MergeConditions {
    /// The approved head commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// The base commit the caller reviewed against.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The tree the caller expects.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
}

impl MergeConditions {
    /// A merge pinned to the approved head only, the one condition GitHub enforces.
    pub fn head(revision: impl Into<String>) -> Self {
        Self {
            head: Some(revision.into()),
            base: None,
            tree: None,
        }
    }

    /// The names of the conditions the caller set, in `head`, `base`, `tree` order.
    pub fn names(&self) -> Vec<&'static str> {
        [
            ("head", &self.head),
            ("base", &self.base),
            ("tree", &self.tree),
        ]
        .into_iter()
        .filter(|(_, value)| value.is_some())
        .map(|(name, _)| name)
        .collect()
    }
}

/// How a pull request is merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MergeMethod {
    /// A merge commit.
    Merge,
    /// One squashed commit.
    Squash,
}

impl MergeMethod {
    /// The method as GitHub and the wire spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            MergeMethod::Merge => "merge",
            MergeMethod::Squash => "squash",
        }
    }
}

/// What `pr.merge` read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergedPr {
    /// The merged pull request.
    pub pr: PrRecord,
    /// The method used.
    pub method: MergeMethod,
    /// The conditions the caller set.
    pub conditions: MergeConditions,
    /// The conditions GitHub enforced: always `head`.
    #[serde(rename = "enforcedConditions")]
    pub enforced_conditions: Vec<String>,
    /// The commit it landed as.
    pub landed: Landed,
    /// When GitHub says it merged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
}

/// The review `pr.review.submit` posted or found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewRecord {
    /// The pull request.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// The review's id.
    pub id: String,
    /// The review's web URL.
    pub url: String,
    /// The commit reviewed.
    pub commit: String,
    /// The caller's key.
    pub key: String,
    /// sha256 of the review body.
    #[serde(rename = "bodyDigest")]
    pub body_digest: String,
}

/// Where one requested review comment went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlacedComment {
    /// The file.
    pub path: String,
    /// The line.
    pub line: u64,
    /// `inline` on its line, or `summary` when the diff does not show the line.
    pub placed: String,
}

/// What `pr.review.submit` read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubmittedReview {
    /// The review.
    pub review: ReviewRecord,
    /// One entry per requested comment, in request order.
    pub comments: Vec<PlacedComment>,
}

/// The stored image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attachment {
    /// A link a comment can embed as an image.
    pub url: String,
    /// sha256 of the stored bytes, hex.
    pub digest: String,
    /// The stored size.
    pub bytes: u64,
    /// The image type as requested.
    #[serde(rename = "contentType")]
    pub content_type: String,
}

/// What `attachment.put` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoredAttachment {
    /// The stored image.
    pub attachment: Attachment,
}

/// Why an issue is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    /// The work is done.
    Completed,
    /// It will not be done.
    NotPlanned,
    /// Another issue covers it.
    Duplicate,
}

impl CloseReason {
    /// The reason as GitHub and the wire spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            CloseReason::Completed => "completed",
            CloseReason::NotPlanned => "not_planned",
            CloseReason::Duplicate => "duplicate",
        }
    }
}

/// One conversation comment with the times and id the engine's sync loop needs. Not a legacy
/// shape: `workitem.comments` carries neither time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimedComment {
    /// GitHub's comment id. Ids grow with creation, so they order comments and serve as a cursor.
    pub id: u64,
    /// The author.
    pub author: Option<Actor>,
    /// When it was written.
    #[serde(rename = "createdAt")]
    pub created_at: String,
    /// When it was last edited.
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    /// The web URL.
    pub url: String,
    /// The body, empty when GitHub has none.
    pub body: String,
}

/// `engine.comments`: the conversation comments of an item after a cursor, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommentsSince {
    /// The item.
    #[serde(rename = "ref")]
    pub item: ItemRef,
    /// The comments whose id is greater than the cursor.
    pub comments: Vec<TimedComment>,
}

/// `engine.pr`: a pull request's state with who merged it, for the sync loop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrStatus {
    /// Identity, branches, head commit and state.
    pub pr: PrRecord,
    /// The title.
    pub title: String,
    /// Opened, merged and closed times.
    pub timestamps: PrTimestamps,
    /// The commit it landed as; `None` until merged.
    pub merge_commit: Option<String>,
    /// Who merged it; `None` until merged, or when GitHub names nobody.
    pub merged_by: Option<Actor>,
}

/// `engine.repo`: what the sync loop asks of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoFacts {
    /// The repository.
    pub repo: RepoRef,
    /// The repository's web URL.
    pub url: String,
    /// `public`, `private` or `internal`.
    pub visibility: String,
    /// The default branch.
    pub default_branch: Option<String>,
}

/// What `engine.comment.post` read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PostedComment {
    /// The new comment.
    pub comment: CommentRecord,
}

/// What a `pr.merge` attempted, kept on its failure so a reader knows what was asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeEvidence {
    /// The method asked for.
    pub method: MergeMethod,
    /// The conditions asked for.
    pub conditions: MergeConditions,
    /// What landed: on a refusal, the earlier merge GitHub reports.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landed: Option<Landed>,
    /// The earlier merge's time, on a refusal that observed the pull request merged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
}

/// Which of the three ways a mutation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailedOutcome {
    /// Nothing was written.
    Refused,
    /// GitHub acknowledged the write, but the read-back disagreed or could not run.
    VerificationFailed,
    /// The request may or may not have reached GitHub.
    OutcomeUnknown,
}

impl FailedOutcome {
    /// The outcome as the wire spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            FailedOutcome::Refused => "refused",
            FailedOutcome::VerificationFailed => "verification_failed",
            FailedOutcome::OutcomeUnknown => "outcome_unknown",
        }
    }
}

/// The evidence a failed mutation owes its caller: which outcome, and what a reconciling
/// operator starts from. A caller never retries a write blindly on anything but `refused`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MutationFailure {
    /// The operation.
    pub op: String,
    /// What it addressed.
    pub target: MutationTarget,
    /// What a merge attempted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge: Option<MergeEvidence>,
    /// Refused, verification failed or unknown.
    pub outcome: FailedOutcome,
    /// The pull request as observed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<PrRecord>,
    /// The work item as observed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workitem: Option<SubjectRecord>,
    /// The comment as observed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<CommentRecord>,
    /// What may remain on the forge, in the operator's words; only on `verification_failed`.
    #[serde(rename = "leaveBehind", skip_serializing_if = "Option::is_none")]
    pub leave_behind: Option<String>,
}

/// What an operation answered, by operation. Serializes as the original `{ "op", "value" }` result.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", content = "value")]
// Answers are built once and moved to their reader; boxing the large ones buys nothing.
#[allow(clippy::large_enum_variant)]
pub enum ForgeValue {
    /// `resolve`.
    #[serde(rename = "resolve")]
    Resolve(Resolution),
    /// `checks.state`.
    #[serde(rename = "checks.state")]
    ChecksState(ChecksState),
    /// `checks.commit`.
    #[serde(rename = "checks.commit")]
    ChecksCommit(CommitChecks),
    /// `checks.logs`.
    #[serde(rename = "checks.logs")]
    ChecksLogs(ChecksLogs),
    /// `workitem.view`.
    #[serde(rename = "workitem.view")]
    WorkItemView(WorkItemView),
    /// `pr.view`; `None` when a head selector found no pull request.
    #[serde(rename = "pr.view")]
    PrView(Option<PrView>),
    /// `pr.reviews`.
    #[serde(rename = "pr.reviews")]
    PrReviews(PrReviews),
    /// `pr.threads`.
    #[serde(rename = "pr.threads")]
    PrThreads(PrThreads),
    /// `workitem.list`.
    #[serde(rename = "workitem.list")]
    WorkItemList(WorkItemList),
    /// `workitem.label.added`.
    #[serde(rename = "workitem.label.added")]
    WorkItemLabelAdded(LabelAdded),
    /// `workitem.search`.
    #[serde(rename = "workitem.search")]
    WorkItemSearch(SearchResult),
    /// `workitem.comments`.
    #[serde(rename = "workitem.comments")]
    WorkItemComments(WorkItemComments),
    /// `pr.merge-state`.
    #[serde(rename = "pr.merge-state")]
    PrMergeState(MergeState),
    /// `pr.files`.
    #[serde(rename = "pr.files")]
    PrFiles(PrFiles),
    /// `actor.self`.
    #[serde(rename = "actor.self")]
    ActorSelf(ActorSelf),
    /// `repo.overview`.
    #[serde(rename = "repo.overview")]
    RepoOverview(RepoOverview),
    /// `pr.merge`.
    #[serde(rename = "pr.merge")]
    PrMerge(Applied<MergedPr>),
    /// `pr.create`.
    #[serde(rename = "pr.create")]
    PrCreate(Applied<AppliedPr>),
    /// `pr.ready`.
    #[serde(rename = "pr.ready")]
    PrReady(Applied<AppliedPr>),
    /// `pr.close`.
    #[serde(rename = "pr.close")]
    PrClose(Applied<AppliedPr>),
    /// `workitem.comment.upsert`.
    #[serde(rename = "workitem.comment.upsert")]
    WorkItemCommentUpsert(Applied<UpsertedComment>),
    /// `workitem.create`.
    #[serde(rename = "workitem.create")]
    WorkItemCreate(Applied<CreatedWorkItem>),
    /// `workitem.close`.
    #[serde(rename = "workitem.close")]
    WorkItemClose(Applied<ClosedWorkItem>),
    /// `workitem.label.add`.
    #[serde(rename = "workitem.label.add")]
    WorkItemLabelAdd(Applied<LabelChange>),
    /// `workitem.label.remove`.
    #[serde(rename = "workitem.label.remove")]
    WorkItemLabelRemove(Applied<LabelChange>),
    /// `workitem.assignee.add`.
    #[serde(rename = "workitem.assignee.add")]
    WorkItemAssigneeAdd(Applied<AssigneeChange>),
    /// `pr.review.submit`.
    #[serde(rename = "pr.review.submit")]
    PrReviewSubmit(Applied<SubmittedReview>),
    /// `attachment.put`.
    #[serde(rename = "attachment.put")]
    AttachmentPut(Applied<StoredAttachment>),
    /// `engine.comments`, an engine-only read.
    #[serde(rename = "engine.comments")]
    EngineComments(CommentsSince),
    /// `engine.pr`, an engine-only read.
    #[serde(rename = "engine.pr")]
    EnginePr(PrStatus),
    /// `engine.repo`, an engine-only read.
    #[serde(rename = "engine.repo")]
    EngineRepo(RepoFacts),
    /// `engine.comment.post`, an engine-only write.
    #[serde(rename = "engine.comment.post")]
    EngineCommentPost(Applied<PostedComment>),
}

/// How a repository commit is chosen for `checks.commit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CommitSelector {
    /// One commit by id.
    Revision {
        /// The commit.
        revision: String,
    },
    /// The head of the default branch.
    DefaultBranch,
}

/// Whether a head selector reads the open pull request only, or the newest in any state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HeadState {
    /// The open pull request of the branch, never one closed earlier.
    Open,
    /// The newest pull request on the branch in any state.
    Any,
}

/// Which pull request `pr.view` reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum PrSelector {
    /// By number.
    Number {
        /// The pull request.
        #[serde(rename = "ref")]
        item: ItemRef,
    },
    /// The pull request of a branch: "does this branch already have one".
    Head {
        /// The repository the pull request targets.
        repo: RepoRef,
        /// The repository the branch lives in.
        #[serde(rename = "headRepo")]
        head_repo: RepoRef,
        /// The branch.
        head: String,
        /// Only a pull request into this base.
        #[serde(skip_serializing_if = "Option::is_none")]
        base: Option<String>,
        /// Open only (the default) or any state.
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<HeadState>,
    },
}

/// One inline finding of a review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewComment {
    /// A repository-relative path.
    pub path: String,
    /// A line of `path` at the reviewed commit.
    pub line: u64,
    /// The finding.
    pub body: String,
}

/// One forge operation with its typed input. Serializes as the object a caller writes to
/// `foundry forge <op> --data`, plus its `op`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "op")]
pub enum ForgeRequest {
    /// Resolve a git remote, or with `web` the web URL of an issue or pull request.
    #[serde(rename = "resolve")]
    Resolve {
        /// The remote or URL; `None` resolves to no forge.
        remote: Option<String>,
        /// Read `remote` as a web URL and answer the issue or pull request it names.
        #[serde(skip_serializing_if = "is_false")]
        web: bool,
    },
    /// Observe the checks of a pull request.
    #[serde(rename = "checks.state")]
    ChecksState {
        /// The pull request.
        #[serde(rename = "ref")]
        item: ItemRef,
        /// Read at this commit instead of the head.
        #[serde(skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
    },
    /// Observe the checks on a commit or on the default branch head.
    #[serde(rename = "checks.commit")]
    ChecksCommit {
        /// The repository.
        repo: RepoRef,
        /// Which commit.
        at: CommitSelector,
    },
    /// Read the end of one check unit's log.
    #[serde(rename = "checks.logs")]
    ChecksLogs {
        /// The repository.
        repo: RepoRef,
        /// The unit.
        unit: CheckUnit,
        /// At most this many bytes; 64 KiB when absent, 1 MiB at most.
        #[serde(rename = "maxBytes", skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u64>,
    },
    /// Read an issue or pull request.
    #[serde(rename = "workitem.view")]
    WorkItemView {
        /// The item.
        #[serde(rename = "ref")]
        item: ItemRef,
    },
    /// Read a pull request by number or by head.
    #[serde(rename = "pr.view")]
    PrView {
        /// Which one.
        selector: PrSelector,
    },
    /// Read submitted reviews and root review comments.
    #[serde(rename = "pr.reviews")]
    PrReviews {
        /// The pull request.
        #[serde(rename = "ref")]
        item: ItemRef,
    },
    /// Read every review thread.
    #[serde(rename = "pr.threads")]
    PrThreads {
        /// The pull request.
        #[serde(rename = "ref")]
        item: ItemRef,
    },
    /// List the open items that carry one label.
    #[serde(rename = "workitem.list")]
    WorkItemList {
        /// The repository.
        repo: RepoRef,
        /// The label.
        label: String,
    },
    /// Read when a label was last added to an item.
    #[serde(rename = "workitem.label.added")]
    WorkItemLabelAdded {
        /// The item.
        subject: SubjectRef,
        /// The label.
        name: String,
    },
    /// Search issues and pull requests by text.
    #[serde(rename = "workitem.search")]
    WorkItemSearch {
        /// The repository.
        repo: RepoRef,
        /// The words, matched by GitHub's own search.
        text: String,
        /// Issues only or pull requests only; both when absent.
        #[serde(skip_serializing_if = "Option::is_none")]
        kind: Option<SubjectKind>,
        /// `open` (the default), `closed` or `any`.
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<SearchState>,
        /// At most this many matches; 30 when absent, 100 at most.
        #[serde(skip_serializing_if = "Option::is_none")]
        limit: Option<u64>,
    },
    /// Read every conversation comment of an item.
    #[serde(rename = "workitem.comments")]
    WorkItemComments {
        /// The item.
        subject: SubjectRef,
    },
    /// Read how far a pull request is behind its base and whether it merges.
    #[serde(rename = "pr.merge-state")]
    PrMergeState {
        /// The pull request.
        #[serde(rename = "ref")]
        item: ItemRef,
    },
    /// Read every file a pull request changes.
    #[serde(rename = "pr.files")]
    PrFiles {
        /// The pull request.
        #[serde(rename = "ref")]
        item: ItemRef,
    },
    /// Read the account the token acts as.
    #[serde(rename = "actor.self")]
    ActorSelf {
        /// The repository the question is asked for.
        repo: RepoRef,
    },
    /// Read a repository at a glance.
    #[serde(rename = "repo.overview")]
    RepoOverview {
        /// The repository.
        repo: RepoRef,
        /// Count merges and closes since this time (RFC 3339).
        since: String,
        /// How many of the newest open items to list; 5 when absent, 20 at most.
        #[serde(skip_serializing_if = "Option::is_none")]
        limit: Option<u64>,
    },
    /// Merge a pull request pinned to its approved head.
    #[serde(rename = "pr.merge")]
    PrMerge {
        /// The pull request.
        #[serde(rename = "ref")]
        item: ItemRef,
        /// Merge commit or squash.
        method: MergeMethod,
        /// The conditions; `head` is required and is the only one GitHub enforces.
        conditions: MergeConditions,
    },
    /// Open a pull request.
    #[serde(rename = "pr.create")]
    PrCreate {
        /// The repository the pull request targets.
        repo: RepoRef,
        /// The repository the branch lives in.
        #[serde(rename = "headRepo")]
        head_repo: RepoRef,
        /// The branch.
        head: String,
        /// The commit the branch must be at.
        #[serde(rename = "headRevision")]
        head_revision: String,
        /// The base branch.
        base: String,
        /// The title.
        title: String,
        /// The body.
        body: String,
        /// Open it as a draft.
        draft: bool,
    },
    /// Take a pull request out of draft.
    #[serde(rename = "pr.ready")]
    PrReady {
        /// The pull request.
        #[serde(rename = "ref")]
        item: ItemRef,
    },
    /// Close a pull request without merging.
    #[serde(rename = "pr.close")]
    PrClose {
        /// The pull request.
        #[serde(rename = "ref")]
        item: ItemRef,
    },
    /// Write the one marked comment on an issue or pull request.
    #[serde(rename = "workitem.comment.upsert")]
    WorkItemCommentUpsert {
        /// The item.
        subject: SubjectRef,
        /// The one-line marker that identifies the comment.
        marker: String,
        /// The body; its first line must be the marker.
        body: String,
    },
    /// Create an issue, or recover the one that already carries the marker.
    #[serde(rename = "workitem.create")]
    WorkItemCreate {
        /// The repository.
        repo: RepoRef,
        /// The title.
        title: String,
        /// The body; its first line must be the marker.
        body: String,
        /// Chosen for this one item and used by no other.
        marker: String,
    },
    /// Close an issue with a reason.
    #[serde(rename = "workitem.close")]
    WorkItemClose {
        /// The issue.
        #[serde(rename = "ref")]
        item: ItemRef,
        /// Why.
        reason: CloseReason,
    },
    /// Add one label to an item, keeping the rest.
    #[serde(rename = "workitem.label.add")]
    WorkItemLabelAdd {
        /// The item.
        subject: SubjectRef,
        /// The label, which must exist in the repository.
        name: String,
    },
    /// Remove one label from an item, keeping the rest.
    #[serde(rename = "workitem.label.remove")]
    WorkItemLabelRemove {
        /// The item.
        subject: SubjectRef,
        /// The label.
        name: String,
    },
    /// Assign one user to an issue, keeping its other assignees.
    #[serde(rename = "workitem.assignee.add")]
    WorkItemAssigneeAdd {
        /// The issue.
        #[serde(rename = "ref")]
        item: ItemRef,
        /// The user's login.
        login: String,
    },
    /// Submit a comment review with inline findings at one commit.
    #[serde(rename = "pr.review.submit")]
    PrReviewSubmit {
        /// The pull request.
        #[serde(rename = "ref")]
        item: ItemRef,
        /// The commit reviewed, which must be the head.
        commit: String,
        /// The caller's identity for this review, such as its run id.
        key: String,
        /// The review's summary.
        summary: String,
        /// The findings.
        comments: Vec<ReviewComment>,
    },
    /// Store an image in the repository and answer a link a comment can embed.
    #[serde(rename = "attachment.put")]
    AttachmentPut {
        /// The repository.
        repo: RepoRef,
        /// `image/png`, `image/jpeg`, `image/gif` or `image/webp`.
        #[serde(rename = "contentType")]
        content_type: String,
        /// The image, base64.
        content: String,
    },
    /// Engine only: the conversation comments of an item after a cursor, with ids and times.
    #[serde(rename = "engine.comments")]
    EngineComments {
        /// The item.
        #[serde(rename = "ref")]
        item: ItemRef,
        /// Only comments whose id is greater than this.
        #[serde(skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
        /// Ask GitHub only for comments changed since this time (RFC 3339), to read fewer pages.
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<String>,
    },
    /// Engine only: a pull request's state with who merged it.
    #[serde(rename = "engine.pr")]
    EnginePr {
        /// The pull request.
        #[serde(rename = "ref")]
        item: ItemRef,
    },
    /// Engine only: a repository's visibility and default branch.
    #[serde(rename = "engine.repo")]
    EngineRepo {
        /// The repository.
        repo: RepoRef,
    },
    /// Engine only: post one new conversation comment.
    #[serde(rename = "engine.comment.post")]
    EngineCommentPost {
        /// The item.
        #[serde(rename = "ref")]
        item: ItemRef,
        /// The body.
        body: String,
    },
}

/// Which states `workitem.search` matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchState {
    /// Open items.
    Open,
    /// Closed items, merged pull requests included.
    Closed,
    /// Both.
    Any,
}

impl SearchState {
    /// The state as the wire spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            SearchState::Open => "open",
            SearchState::Closed => "closed",
            SearchState::Any => "any",
        }
    }
}

/// What an audit record names as an operation's target: an item, a repository, or nothing.
pub type AuditTarget = Option<MutationTarget>;

impl ForgeRequest {
    /// The operation's name as the CLI and the audit spell it.
    pub fn op(&self) -> &'static str {
        match self {
            ForgeRequest::Resolve { .. } => "resolve",
            ForgeRequest::ChecksState { .. } => "checks.state",
            ForgeRequest::ChecksCommit { .. } => "checks.commit",
            ForgeRequest::ChecksLogs { .. } => "checks.logs",
            ForgeRequest::WorkItemView { .. } => "workitem.view",
            ForgeRequest::PrView { .. } => "pr.view",
            ForgeRequest::PrReviews { .. } => "pr.reviews",
            ForgeRequest::PrThreads { .. } => "pr.threads",
            ForgeRequest::WorkItemList { .. } => "workitem.list",
            ForgeRequest::WorkItemLabelAdded { .. } => "workitem.label.added",
            ForgeRequest::WorkItemSearch { .. } => "workitem.search",
            ForgeRequest::WorkItemComments { .. } => "workitem.comments",
            ForgeRequest::PrMergeState { .. } => "pr.merge-state",
            ForgeRequest::PrFiles { .. } => "pr.files",
            ForgeRequest::ActorSelf { .. } => "actor.self",
            ForgeRequest::RepoOverview { .. } => "repo.overview",
            ForgeRequest::PrMerge { .. } => "pr.merge",
            ForgeRequest::PrCreate { .. } => "pr.create",
            ForgeRequest::PrReady { .. } => "pr.ready",
            ForgeRequest::PrClose { .. } => "pr.close",
            ForgeRequest::WorkItemCommentUpsert { .. } => "workitem.comment.upsert",
            ForgeRequest::WorkItemCreate { .. } => "workitem.create",
            ForgeRequest::WorkItemClose { .. } => "workitem.close",
            ForgeRequest::WorkItemLabelAdd { .. } => "workitem.label.add",
            ForgeRequest::WorkItemLabelRemove { .. } => "workitem.label.remove",
            ForgeRequest::WorkItemAssigneeAdd { .. } => "workitem.assignee.add",
            ForgeRequest::PrReviewSubmit { .. } => "pr.review.submit",
            ForgeRequest::AttachmentPut { .. } => "attachment.put",
            ForgeRequest::EngineComments { .. } => "engine.comments",
            ForgeRequest::EnginePr { .. } => "engine.pr",
            ForgeRequest::EngineRepo { .. } => "engine.repo",
            ForgeRequest::EngineCommentPost { .. } => "engine.comment.post",
        }
    }

    /// Whether the operation writes. A write runs once and is never repeated on a failure.
    pub fn is_mutation(&self) -> bool {
        matches!(
            self,
            ForgeRequest::PrMerge { .. }
                | ForgeRequest::PrCreate { .. }
                | ForgeRequest::PrReady { .. }
                | ForgeRequest::PrClose { .. }
                | ForgeRequest::WorkItemCommentUpsert { .. }
                | ForgeRequest::WorkItemCreate { .. }
                | ForgeRequest::WorkItemClose { .. }
                | ForgeRequest::WorkItemLabelAdd { .. }
                | ForgeRequest::WorkItemLabelRemove { .. }
                | ForgeRequest::WorkItemAssigneeAdd { .. }
                | ForgeRequest::PrReviewSubmit { .. }
                | ForgeRequest::AttachmentPut { .. }
                | ForgeRequest::EngineCommentPost { .. }
        )
    }

    /// What the operation addresses: an item, a repository, or nothing for a `resolve`.
    /// Follows `requestTarget` in the workflow contract.
    pub fn target(&self) -> AuditTarget {
        use ForgeRequest as R;
        match self {
            R::Resolve { .. } => None,
            R::ChecksCommit { repo, .. }
            | R::ChecksLogs { repo, .. }
            | R::WorkItemList { repo, .. }
            | R::WorkItemSearch { repo, .. }
            | R::ActorSelf { repo }
            | R::RepoOverview { repo, .. }
            | R::PrCreate { repo, .. }
            | R::WorkItemCreate { repo, .. }
            | R::AttachmentPut { repo, .. }
            | R::EngineRepo { repo } => Some(MutationTarget::Repo(repo.clone())),
            R::PrView { selector } => Some(match selector {
                PrSelector::Number { item } => MutationTarget::Item(item.clone()),
                PrSelector::Head { repo, .. } => MutationTarget::Repo(repo.clone()),
            }),
            R::WorkItemLabelAdded { subject, .. }
            | R::WorkItemComments { subject }
            | R::WorkItemCommentUpsert { subject, .. }
            | R::WorkItemLabelAdd { subject, .. }
            | R::WorkItemLabelRemove { subject, .. } => {
                Some(MutationTarget::Item(subject.item.clone()))
            }
            R::ChecksState { item, .. }
            | R::WorkItemView { item }
            | R::PrReviews { item }
            | R::PrThreads { item }
            | R::PrMergeState { item }
            | R::PrFiles { item }
            | R::PrMerge { item, .. }
            | R::PrReady { item }
            | R::PrClose { item }
            | R::WorkItemClose { item, .. }
            | R::WorkItemAssigneeAdd { item, .. }
            | R::PrReviewSubmit { item, .. }
            | R::EngineComments { item, .. }
            | R::EnginePr { item }
            | R::EngineCommentPost { item, .. } => Some(MutationTarget::Item(item.clone())),
        }
    }

    /// The repository the operation acts on; `None` for a `resolve`, which names a remote.
    pub fn repo(&self) -> Option<&RepoRef> {
        use ForgeRequest as R;
        match self {
            R::Resolve { .. } => None,
            R::ChecksCommit { repo, .. }
            | R::ChecksLogs { repo, .. }
            | R::WorkItemList { repo, .. }
            | R::WorkItemSearch { repo, .. }
            | R::ActorSelf { repo }
            | R::RepoOverview { repo, .. }
            | R::PrCreate { repo, .. }
            | R::WorkItemCreate { repo, .. }
            | R::AttachmentPut { repo, .. }
            | R::EngineRepo { repo } => Some(repo),
            R::PrView { selector } => Some(match selector {
                PrSelector::Number { item } => &item.repo,
                PrSelector::Head { repo, .. } => repo,
            }),
            R::WorkItemLabelAdded { subject, .. }
            | R::WorkItemComments { subject }
            | R::WorkItemCommentUpsert { subject, .. }
            | R::WorkItemLabelAdd { subject, .. }
            | R::WorkItemLabelRemove { subject, .. } => Some(&subject.item.repo),
            R::ChecksState { item, .. }
            | R::WorkItemView { item }
            | R::PrReviews { item }
            | R::PrThreads { item }
            | R::PrMergeState { item }
            | R::PrFiles { item }
            | R::PrMerge { item, .. }
            | R::PrReady { item }
            | R::PrClose { item }
            | R::WorkItemClose { item, .. }
            | R::WorkItemAssigneeAdd { item, .. }
            | R::PrReviewSubmit { item, .. }
            | R::EngineComments { item, .. }
            | R::EnginePr { item }
            | R::EngineCommentPost { item, .. } => Some(&item.repo),
        }
    }

    /// What a merge attempted, for the evidence of its failure.
    pub(crate) fn merge_attempt(&self) -> Option<MergeEvidence> {
        match self {
            ForgeRequest::PrMerge {
                method, conditions, ..
            } => Some(MergeEvidence {
                method: *method,
                conditions: conditions.clone(),
                landed: None,
                merged_at: None,
            }),
            _ => None,
        }
    }
}
