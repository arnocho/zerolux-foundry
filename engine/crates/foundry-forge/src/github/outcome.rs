use crate::error::{ErrorKind, Fault, ForgeError, ForgeFailure, Stop};
use crate::model::{
    Applied, CommentRecord, FailedOutcome, ForgeRequest, Landed, MergeEvidence, MutationFailure,
    MutationTarget, PrRecord, SubjectRecord,
};

/// What a failed mutation observed on the forge, for the operator who reconciles it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Observed {
    /// The pull request as read back.
    pub pr: Option<PrRecord>,
    /// The comment as read back.
    pub comment: Option<CommentRecord>,
    /// The work item as read back.
    pub workitem: Option<SubjectRecord>,
    /// What a merge landed as.
    pub landed: Option<Landed>,
}

impl Observed {
    pub(crate) fn pr(pr: PrRecord) -> Self {
        Self {
            pr: Some(pr),
            ..Self::default()
        }
    }

    pub(crate) fn workitem(workitem: SubjectRecord) -> Self {
        Self {
            workitem: Some(workitem),
            ..Self::default()
        }
    }
}

/// The identity of one mutation attempt: what every piece of failure evidence starts from.
#[derive(Debug, Clone)]
pub(crate) struct Mutation {
    /// The operation.
    pub op: &'static str,
    /// What it addresses.
    pub target: MutationTarget,
    /// What a merge attempted.
    pub merge: Option<MergeEvidence>,
}

impl Mutation {
    /// The evidence base of `request`; `None` for a read, which has none.
    pub(crate) fn of(request: &ForgeRequest) -> Option<Self> {
        if !request.is_mutation() {
            return None;
        }
        Some(Self {
            op: request.op(),
            target: request.target()?,
            merge: request.merge_attempt(),
        })
    }

    fn evidence(&self, outcome: FailedOutcome) -> MutationFailure {
        MutationFailure {
            op: self.op.to_owned(),
            target: self.target.clone(),
            merge: self.merge.clone(),
            outcome,
            observed: None,
            workitem: None,
            comment: None,
            leave_behind: None,
        }
    }

    /// Nothing was written.
    pub(crate) fn refused_failure(&self, error: ForgeError) -> ForgeFailure {
        ForgeFailure {
            error,
            mutation: Some(Box::new(self.evidence(FailedOutcome::Refused))),
        }
    }

    /// Nothing was written, decided by the handler.
    pub(crate) fn refused(&self, kind: ErrorKind, message: impl Into<String>) -> Stop {
        Stop::Failure(self.refused_failure(ForgeError::new(kind, message)))
    }

    /// Nothing was written, and this is the pull request as GitHub holds it. `earlier` adds to
    /// a refused merge's evidence what GitHub reports of an earlier merge.
    pub(crate) fn refused_observing(
        &self,
        kind: ErrorKind,
        message: impl Into<String>,
        observed: PrRecord,
        earlier: Option<(Landed, Option<String>)>,
    ) -> Stop {
        let mut failure = self.refused_failure(ForgeError::new(kind, message));
        if let Some(evidence) = failure.mutation.as_deref_mut() {
            evidence.observed = Some(observed);
            if let (Some(merge), Some((landed, merged_at))) = (evidence.merge.as_mut(), earlier) {
                merge.landed = Some(landed);
                merge.merged_at = merged_at;
            }
        }
        Stop::Failure(failure)
    }

    /// The request may or may not have reached GitHub.
    pub(crate) fn unknown_failure(&self, error: ForgeError) -> ForgeFailure {
        ForgeFailure {
            error,
            mutation: Some(Box::new(self.evidence(FailedOutcome::OutcomeUnknown))),
        }
    }

    /// The request may or may not have reached GitHub, decided by the handler.
    pub(crate) fn unknown(&self, kind: ErrorKind, message: impl Into<String>) -> Stop {
        Stop::Failure(self.unknown_failure(ForgeError::new(kind, message)))
    }

    fn unverified_failure(
        &self,
        error: ForgeError,
        leave_behind: &str,
        observed: Observed,
    ) -> ForgeFailure {
        let mut evidence = self.evidence(FailedOutcome::VerificationFailed);
        evidence.leave_behind = Some(leave_behind.to_owned());
        if let (Some(merge), Some(landed)) = (evidence.merge.as_mut(), observed.landed) {
            merge.landed = Some(landed);
        }
        evidence.observed = observed.pr;
        evidence.comment = observed.comment;
        evidence.workitem = observed.workitem;
        ForgeFailure {
            error,
            mutation: Some(Box::new(evidence)),
        }
    }

    /// GitHub acknowledged the write and the read-back disagreed: an `invalid_response` that
    /// says what may remain on the forge.
    pub(crate) fn unverified(&self, cause: &str, leave_behind: &str, observed: Observed) -> Stop {
        Stop::Failure(self.unverified_failure(
            ForgeError::new(ErrorKind::InvalidResponse, cause),
            leave_behind,
            observed,
        ))
    }

    /// The read-back after an acknowledged write could not run. GitHub's own error is kept, so
    /// a rate limit, a revoked token or an outage stays apart from a malformed answer.
    pub(crate) fn unreadable_failure(
        &self,
        context: &str,
        cause: Fault,
        leave_behind: &str,
        observed: Observed,
    ) -> ForgeFailure {
        let mut error = cause.error;
        error.message = format!("{context}: {}", error.message);
        self.unverified_failure(error, leave_behind, observed)
    }

    /// As [`Mutation::unreadable_failure`], for a handler that stops on it.
    pub(crate) fn unreadable(
        &self,
        context: &str,
        cause: Fault,
        leave_behind: &str,
        observed: Observed,
    ) -> Stop {
        Stop::Failure(self.unreadable_failure(context, cause, leave_behind, observed))
    }

    /// The write was performed, or was already in place, and was read back.
    pub(crate) fn applied<T>(&self, changed: bool, detail: T) -> Applied<T> {
        Applied::new(self.target.clone(), changed, detail)
    }
}
