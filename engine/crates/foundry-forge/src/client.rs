//! One typed method per forge operation, over any [`Forge`].
//!
//! The trait has a single `call`, so a transport forwards one thing. Engine code wants
//! `forge.pr_view(...)` and a typed value back; [`ForgeClient`] gives it that, with the
//! declared operations of the caller attached to every call.

use std::sync::Arc;

use crate::error::ForgeFailure;
use crate::forge::{CallContext, CheckAnswer, Forge, ForgeAnswer, mismatched};
use crate::model::{
    ActorSelf, Applied, AppliedPr, AssigneeChange, CheckUnit, ChecksLogs, ChecksState, CloseReason,
    ClosedWorkItem, CommentsSince, CommitChecks, CommitSelector, CreatedWorkItem, ForgeRequest,
    ForgeValue, ItemRef, LabelAdded, LabelChange, MergeConditions, MergeMethod, MergeState,
    MergedPr, PostedComment, PrFiles, PrReviews, PrSelector, PrStatus, PrThreads, PrView,
    RepoFacts, RepoOverview, RepoRef, Resolution, ReviewComment, SearchResult, SearchState,
    StoredAttachment, SubjectKind, SubjectRef, SubmittedReview, UpsertedComment, WorkItemComments,
    WorkItemList, WorkItemView,
};
use crate::request::CheckRequest;

/// A forge with the caller's declaration attached: what a step, or the engine's own loop,
/// holds to talk to GitHub.
#[derive(Clone)]
pub struct ForgeClient {
    forge: Arc<dyn Forge>,
    context: CallContext,
}

impl std::fmt::Debug for ForgeClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForgeClient")
            .field("context", &self.context)
            .finish_non_exhaustive()
    }
}

/// Generates one typed method: build the request, call, and take the operation's own value.
macro_rules! operation {
    (
        $(#[$doc:meta])*
        $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $out:ty = $variant:ident, $request:expr
    ) => {
        $(#[$doc])*
        pub async fn $name(&self, $($arg: $ty),*) -> Result<$out, ForgeFailure> {
            let request: ForgeRequest = $request;
            let operation = request.op();
            match self.call(request).await.outcome? {
                ForgeValue::$variant(value) => Ok(value),
                _ => Err(mismatched(operation)),
            }
        }
    };
}

impl ForgeClient {
    /// A client that declares nothing: every operation is within its bounds.
    pub fn new(forge: Arc<dyn Forge>) -> Self {
        Self {
            forge,
            context: CallContext::new(),
        }
    }

    /// The same forge for a step that declared `operations`. A call outside them is reported
    /// on its answer and in its audit; a later broker refuses it.
    pub fn declaring<I, S>(&self, operations: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            forge: Arc::clone(&self.forge),
            context: CallContext::declaring(operations),
        }
    }

    /// The forge underneath.
    pub fn forge(&self) -> &Arc<dyn Forge> {
        &self.forge
    }

    /// Run one operation and keep the whole answer, for a caller that records its audit.
    pub async fn call(&self, request: ForgeRequest) -> ForgeAnswer {
        self.forge.call(request, &self.context).await
    }

    /// `forge check`.
    pub async fn check(&self, request: &CheckRequest) -> CheckAnswer {
        self.forge.check(request).await
    }

    operation! {
        /// `resolve`: the repository a git remote names, or no forge.
        resolve(remote: &str) -> Resolution = Resolve,
        ForgeRequest::Resolve { remote: Some(remote.to_owned()), web: false }
    }

    operation! {
        /// `resolve` with `web`: the issue or pull request a web URL names.
        resolve_url(url: &str) -> Resolution = Resolve,
        ForgeRequest::Resolve { remote: Some(url.to_owned()), web: true }
    }

    operation! {
        /// `checks.state`: the checks of a pull request at its head, or at `revision`.
        checks_state(item: &ItemRef, revision: Option<&str>) -> ChecksState = ChecksState,
        ForgeRequest::ChecksState { item: item.clone(), revision: revision.map(str::to_owned) }
    }

    operation! {
        /// `checks.commit`: the checks on one commit or on the default branch's head.
        checks_commit(repo: &RepoRef, at: CommitSelector) -> CommitChecks = ChecksCommit,
        ForgeRequest::ChecksCommit { repo: repo.clone(), at }
    }

    operation! {
        /// `checks.logs`: the end of one check unit's log.
        checks_logs(repo: &RepoRef, unit: &CheckUnit, max_bytes: Option<u64>) -> ChecksLogs = ChecksLogs,
        ForgeRequest::ChecksLogs { repo: repo.clone(), unit: unit.clone(), max_bytes }
    }

    operation! {
        /// `workitem.view`: an issue or pull request with its title, body and labels.
        workitem_view(item: &ItemRef) -> WorkItemView = WorkItemView,
        ForgeRequest::WorkItemView { item: item.clone() }
    }

    operation! {
        /// `pr.view`: a pull request by number or by head; `None` when a head has none.
        pr_view(selector: PrSelector) -> Option<PrView> = PrView,
        ForgeRequest::PrView { selector }
    }

    operation! {
        /// `pr.reviews`: submitted reviews and root review comments.
        pr_reviews(item: &ItemRef) -> PrReviews = PrReviews,
        ForgeRequest::PrReviews { item: item.clone() }
    }

    operation! {
        /// `pr.threads`: every review thread with its comments.
        pr_threads(item: &ItemRef) -> PrThreads = PrThreads,
        ForgeRequest::PrThreads { item: item.clone() }
    }

    operation! {
        /// `workitem.list`: the open issues and pull requests that carry `label`.
        workitem_list(repo: &RepoRef, label: &str) -> WorkItemList = WorkItemList,
        ForgeRequest::WorkItemList { repo: repo.clone(), label: label.to_owned() }
    }

    operation! {
        /// `workitem.label.added`: when `name` was last added to the item, and by whom.
        workitem_label_added(subject: &SubjectRef, name: &str) -> LabelAdded = WorkItemLabelAdded,
        ForgeRequest::WorkItemLabelAdded { subject: subject.clone(), name: name.to_owned() }
    }

    operation! {
        /// `workitem.search`: issues and pull requests that match free text.
        workitem_search(
            repo: &RepoRef,
            text: &str,
            kind: Option<SubjectKind>,
            state: Option<SearchState>,
            limit: Option<u64>,
        ) -> SearchResult = WorkItemSearch,
        ForgeRequest::WorkItemSearch { repo: repo.clone(), text: text.to_owned(), kind, state, limit }
    }

    operation! {
        /// `workitem.comments`: every conversation comment of an item.
        workitem_comments(subject: &SubjectRef) -> WorkItemComments = WorkItemComments,
        ForgeRequest::WorkItemComments { subject: subject.clone() }
    }

    operation! {
        /// `pr.merge-state`: how far a pull request is behind its base and whether it merges.
        pr_merge_state(item: &ItemRef) -> MergeState = PrMergeState,
        ForgeRequest::PrMergeState { item: item.clone() }
    }

    operation! {
        /// `pr.files`: every file a pull request changes, with its patch.
        pr_files(item: &ItemRef) -> PrFiles = PrFiles,
        ForgeRequest::PrFiles { item: item.clone() }
    }

    operation! {
        /// `actor.self`: the account the token acts as.
        actor_self(repo: &RepoRef) -> ActorSelf = ActorSelf,
        ForgeRequest::ActorSelf { repo: repo.clone() }
    }

    operation! {
        /// `repo.overview`: a repository at a glance.
        repo_overview(repo: &RepoRef, since: &str, limit: Option<u64>) -> RepoOverview = RepoOverview,
        ForgeRequest::RepoOverview { repo: repo.clone(), since: since.to_owned(), limit }
    }

    operation! {
        /// `pr.merge`: merge a pull request pinned to its approved head.
        pr_merge(item: &ItemRef, method: MergeMethod, conditions: MergeConditions) -> Applied<MergedPr> = PrMerge,
        ForgeRequest::PrMerge { item: item.clone(), method, conditions }
    }

    operation! {
        /// `pr.ready`: take a pull request out of draft.
        pr_ready(item: &ItemRef) -> Applied<AppliedPr> = PrReady,
        ForgeRequest::PrReady { item: item.clone() }
    }

    operation! {
        /// `pr.close`: close a pull request without merging.
        pr_close(item: &ItemRef) -> Applied<AppliedPr> = PrClose,
        ForgeRequest::PrClose { item: item.clone() }
    }

    operation! {
        /// `workitem.comment.upsert`: write the one comment that carries `marker`.
        workitem_comment_upsert(subject: &SubjectRef, marker: &str, body: &str) -> Applied<UpsertedComment> = WorkItemCommentUpsert,
        ForgeRequest::WorkItemCommentUpsert {
            subject: subject.clone(),
            marker: marker.to_owned(),
            body: body.to_owned(),
        }
    }

    operation! {
        /// `workitem.create`: create an issue, or recover the one that carries `marker`.
        workitem_create(repo: &RepoRef, title: &str, body: &str, marker: &str) -> Applied<CreatedWorkItem> = WorkItemCreate,
        ForgeRequest::WorkItemCreate {
            repo: repo.clone(),
            title: title.to_owned(),
            body: body.to_owned(),
            marker: marker.to_owned(),
        }
    }

    operation! {
        /// `workitem.close`: close an issue with a reason.
        workitem_close(item: &ItemRef, reason: CloseReason) -> Applied<ClosedWorkItem> = WorkItemClose,
        ForgeRequest::WorkItemClose { item: item.clone(), reason }
    }

    operation! {
        /// `workitem.label.add`: add one label to an item.
        workitem_label_add(subject: &SubjectRef, name: &str) -> Applied<LabelChange> = WorkItemLabelAdd,
        ForgeRequest::WorkItemLabelAdd { subject: subject.clone(), name: name.to_owned() }
    }

    operation! {
        /// `workitem.label.remove`: remove one label from an item.
        workitem_label_remove(subject: &SubjectRef, name: &str) -> Applied<LabelChange> = WorkItemLabelRemove,
        ForgeRequest::WorkItemLabelRemove { subject: subject.clone(), name: name.to_owned() }
    }

    operation! {
        /// `workitem.assignee.add`: assign one user to an issue.
        workitem_assignee_add(item: &ItemRef, login: &str) -> Applied<AssigneeChange> = WorkItemAssigneeAdd,
        ForgeRequest::WorkItemAssigneeAdd { item: item.clone(), login: login.to_owned() }
    }

    operation! {
        /// `pr.review.submit`: a comment review of the pull request at exactly `commit`.
        pr_review_submit(
            item: &ItemRef,
            commit: &str,
            key: &str,
            summary: &str,
            comments: Vec<ReviewComment>,
        ) -> Applied<SubmittedReview> = PrReviewSubmit,
        ForgeRequest::PrReviewSubmit {
            item: item.clone(),
            commit: commit.to_owned(),
            key: key.to_owned(),
            summary: summary.to_owned(),
            comments,
        }
    }

    operation! {
        /// `attachment.put`: store a base64 image in the repository and get a link to embed.
        attachment_put(repo: &RepoRef, content_type: &str, content: &str) -> Applied<StoredAttachment> = AttachmentPut,
        ForgeRequest::AttachmentPut {
            repo: repo.clone(),
            content_type: content_type.to_owned(),
            content: content.to_owned(),
        }
    }

    operation! {
        /// Engine only: the conversation comments of an item whose id is greater than `after`.
        comments_since(item: &ItemRef, after: Option<u64>, since: Option<&str>) -> CommentsSince = EngineComments,
        ForgeRequest::EngineComments { item: item.clone(), after, since: since.map(str::to_owned) }
    }

    operation! {
        /// Engine only: a pull request's state with who merged it.
        pr_status(item: &ItemRef) -> PrStatus = EnginePr,
        ForgeRequest::EnginePr { item: item.clone() }
    }

    operation! {
        /// Engine only: a repository's visibility and default branch.
        repo_facts(repo: &RepoRef) -> RepoFacts = EngineRepo,
        ForgeRequest::EngineRepo { repo: repo.clone() }
    }

    operation! {
        /// Engine only: post one new conversation comment.
        comment_post(item: &ItemRef, body: &str) -> Applied<PostedComment> = EngineCommentPost,
        ForgeRequest::EngineCommentPost { item: item.clone(), body: body.to_owned() }
    }

    /// `pr.create`: open a pull request and verify it by reading it back.
    pub async fn pr_create(
        &self,
        request: NewPullRequest,
    ) -> Result<Applied<AppliedPr>, ForgeFailure> {
        let request = ForgeRequest::PrCreate {
            repo: request.repo,
            head_repo: request.head_repo,
            head: request.head,
            head_revision: request.head_revision,
            base: request.base,
            title: request.title,
            body: request.body,
            draft: request.draft,
        };
        match self.call(request).await.outcome? {
            ForgeValue::PrCreate(value) => Ok(value),
            _ => Err(mismatched("pr.create")),
        }
    }
}

/// What `pr.create` needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPullRequest {
    /// The repository the pull request targets.
    pub repo: RepoRef,
    /// The repository the branch lives in; the same as `repo` unless it is a fork.
    pub head_repo: RepoRef,
    /// The branch.
    pub head: String,
    /// The commit the branch must be at.
    pub head_revision: String,
    /// The base branch.
    pub base: String,
    /// The title.
    pub title: String,
    /// The body.
    pub body: String,
    /// Open it as a draft.
    pub draft: bool,
}
