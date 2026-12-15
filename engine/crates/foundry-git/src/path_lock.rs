/// How long a run that was created but never began keeps a path: after this many
/// milliseconds it is taken for the leftover of a start that died (`STALE_PENDING_AGE_MS`).
pub const STALE_PENDING_MS: i64 = 5 * 60 * 1000;

/// Where a run that may hold a path is in its life. A run in any other state holds nothing
/// and is not given to [`path_lock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HolderStatus {
    /// Created, not executing yet. Holds the path only while it is recent.
    Pending,
    /// Executing.
    Running,
    /// Waiting for something, with its work in the checkout.
    Paused,
}

impl HolderStatus {
    /// The status as the store and the reference spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Paused => "paused",
        }
    }
}

/// A run recorded on a working path. Instants are milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathClaim<'a> {
    /// The run's id.
    pub run_id: &'a str,
    /// Its workflow, named in the refusal.
    pub workflow: &'a str,
    /// Where it is in its life.
    pub status: HolderStatus,
    /// When it was created.
    pub started_at_ms: i64,
    /// When its current stretch of execution began, for a run that was resumed.
    pub active_phase_started_at_ms: Option<i64>,
}

impl PathClaim<'_> {
    /// The instant that orders claims on a path: the later of the run's creation and the
    /// start of its current stretch of execution.
    pub fn priority_ms(&self) -> i64 {
        self.active_phase_started_at_ms
            .map_or(self.started_at_ms, |phase| phase.max(self.started_at_ms))
    }

    /// Whether the run holds its path at `now_ms`.
    pub fn holds(&self, now_ms: i64) -> bool {
        match self.status {
            HolderStatus::Running | HolderStatus::Paused => true,
            HolderStatus::Pending => self.started_at_ms > now_ms - STALE_PENDING_MS,
        }
    }
}

/// May `run` execute in its working path? `on_path` holds the other runs recorded on the
/// same path (`run` itself may be among them and is ignored). Returns the run that holds
/// the path ahead of `run`, or `None` when the path is free for it.
///
/// A claim is ahead when it holds the path and is older by [`PathClaim::priority_ms`], the
/// smaller run id winning a tie. When several are ahead, the oldest is named.
pub fn path_lock<'a, 'c>(
    run: &PathClaim<'_>,
    on_path: &'c [PathClaim<'a>],
    now_ms: i64,
) -> Option<&'c PathClaim<'a>> {
    let own = (run.priority_ms(), run.run_id);
    on_path
        .iter()
        .filter(|other| other.run_id != run.run_id && other.holds(now_ms))
        .filter(|other| (other.priority_ms(), other.run_id) < own)
        .min_by_key(|other| (other.priority_ms(), other.run_id))
}

/// The error of the run that found its path held, in the reference's words.
pub fn path_in_use_error(holder: &PathClaim<'_>) -> String {
    format!(
        "Workflow already active on this path ({}): {}",
        holder.status.as_str(),
        holder.workflow
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn claim(run_id: &'static str, status: HolderStatus, started_at_ms: i64) -> PathClaim<'static> {
        PathClaim {
            run_id,
            workflow: "build",
            status,
            started_at_ms,
            active_phase_started_at_ms: None,
        }
    }

    #[test]
    fn the_older_run_keeps_the_path() {
        let older = claim("run-a", HolderStatus::Running, NOW - 60_000);
        let newer = claim("run-b", HolderStatus::Pending, NOW - 1_000);
        let rows = [older, newer];
        assert_eq!(path_lock(&newer, &rows, NOW), Some(&older));
        assert_eq!(path_lock(&older, &rows, NOW), None);
        assert_eq!(
            path_in_use_error(&older),
            "Workflow already active on this path (running): build"
        );
    }

    #[test]
    fn a_free_path_and_ended_neighbours_block_nothing() {
        let run = claim("run-a", HolderStatus::Pending, NOW);
        assert_eq!(path_lock(&run, &[], NOW), None);
        assert_eq!(path_lock(&run, &[run], NOW), None);
    }

    #[test]
    fn a_paused_run_holds_its_path() {
        let paused = claim("run-a", HolderStatus::Paused, NOW - 86_400_000);
        let run = claim("run-b", HolderStatus::Pending, NOW);
        assert_eq!(path_lock(&run, &[paused], NOW), Some(&paused));
    }

    #[test]
    fn a_pending_run_holds_only_while_recent() {
        let run = claim("run-z", HolderStatus::Pending, NOW);
        let recent = claim("run-a", HolderStatus::Pending, NOW - STALE_PENDING_MS + 1);
        let stale = claim("run-b", HolderStatus::Pending, NOW - STALE_PENDING_MS);
        assert_eq!(path_lock(&run, &[recent], NOW), Some(&recent));
        assert_eq!(path_lock(&run, &[stale], NOW), None);
    }

    #[test]
    fn the_same_instant_is_settled_by_the_run_id() {
        let first = claim("run-a", HolderStatus::Pending, NOW);
        let second = claim("run-b", HolderStatus::Pending, NOW);
        let rows = [second, first];
        assert_eq!(path_lock(&second, &rows, NOW), Some(&first));
        assert_eq!(path_lock(&first, &rows, NOW), None);
    }

    #[test]
    fn a_resumed_run_queues_behind_what_began_before_its_resume() {
        let resumed = PathClaim {
            active_phase_started_at_ms: Some(NOW - 1_000),
            ..claim("run-a", HolderStatus::Running, NOW - 3_600_000)
        };
        let between = claim("run-b", HolderStatus::Running, NOW - 60_000);
        let rows = [resumed, between];
        assert_eq!(resumed.priority_ms(), NOW - 1_000);
        assert_eq!(path_lock(&resumed, &rows, NOW), Some(&between));
        assert_eq!(path_lock(&between, &rows, NOW), None);
        // A phase recorded before the creation time does not move the run back.
        let odd = PathClaim {
            active_phase_started_at_ms: Some(NOW - 10),
            ..claim("run-c", HolderStatus::Running, NOW)
        };
        assert_eq!(odd.priority_ms(), NOW);
    }

    #[test]
    fn the_oldest_of_several_holders_is_named() {
        let run = claim("run-z", HolderStatus::Pending, NOW);
        let a = claim("run-a", HolderStatus::Running, NOW - 10);
        let b = claim("run-b", HolderStatus::Paused, NOW - 20);
        assert_eq!(path_lock(&run, &[a, b], NOW), Some(&b));
    }
}
