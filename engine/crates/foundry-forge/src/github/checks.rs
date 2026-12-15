use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ErrorKind, Fault, ForgeError};
use crate::github::api::{Api, encode_component, response_error, shape};
use crate::github::wire::Id;
use crate::model::{
    CheckCounts, CheckLog, CheckObservation, CheckSet, CheckState, CheckSummary, CheckUnit,
    CheckUnitKind, ChecksLogs, ChecksState, CommitChecks, CommitSelector, ItemRef, RepoRef,
    RerunGroup,
};
use crate::request::CHECKS_LOGS_DEFAULT_BYTES;

/// The conclusions the forge contract names; any other word GitHub sends reads `unknown`.
const KNOWN_RESULTS: [&str; 10] = [
    "success",
    "failure",
    "neutral",
    "cancelled",
    "skipped",
    "timed_out",
    "action_required",
    "stale",
    "startup_failure",
    "unknown",
];

fn check_phase(status: &str) -> &'static str {
    match status {
        "queued" | "pending" | "waiting" | "requested" => "pending",
        "in_progress" => "running",
        "completed" | "success" | "failure" | "error" => "completed",
        _ => "unknown",
    }
}

fn check_result(value: Option<&str>) -> Option<String> {
    value.map(|word| {
        if KNOWN_RESULTS.contains(&word) {
            word.to_owned()
        } else {
            "unknown".to_owned()
        }
    })
}

/// What a concluded check comes to. Every source of check facts classifies through this
/// table so the sources agree.
fn concluded_state(result: &str) -> CheckState {
    match result {
        "success" | "neutral" | "skipped" => CheckState::Green,
        "action_required" => CheckState::Gated,
        "failure" | "cancelled" | "timed_out" | "stale" | "startup_failure" => CheckState::Red,
        _ => CheckState::Unknown,
    }
}

/// The state of a set of checks: red as soon as one failed, then gated, unknown, pending,
/// green; `none` for an empty set.
pub(crate) fn summarize(units: &[CheckObservation]) -> CheckSummary {
    let mut counts = CheckCounts {
        total: u64::try_from(units.len()).unwrap_or(u64::MAX),
        ..CheckCounts::default()
    };
    for unit in units {
        match unit.state {
            CheckState::Green => counts.green += 1,
            CheckState::Red => counts.red += 1,
            CheckState::Pending => counts.pending += 1,
            CheckState::Gated => counts.gated += 1,
            CheckState::Unknown => counts.unknown += 1,
            CheckState::None => {}
        }
    }
    let state = if counts.red > 0 {
        CheckState::Red
    } else if counts.gated > 0 {
        CheckState::Gated
    } else if counts.unknown > 0 {
        CheckState::Unknown
    } else if counts.pending > 0 {
        CheckState::Pending
    } else if counts.green > 0 {
        CheckState::Green
    } else {
        CheckState::None
    };
    CheckSummary { state, counts }
}

#[derive(Deserialize)]
struct Sha {
    sha: String,
}

#[derive(Deserialize)]
struct BaseBranch {
    #[serde(rename = "ref")]
    branch: String,
}

#[derive(Deserialize)]
struct PullForChecks {
    head: Sha,
    base: BaseBranch,
}

#[derive(Debug, Clone, Deserialize)]
struct Suite {
    id: i64,
}

#[derive(Debug, Clone, Deserialize)]
struct App {
    #[serde(default)]
    slug: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct CheckRun {
    id: i64,
    name: String,
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    check_suite: Option<Suite>,
    #[serde(default)]
    app: Option<App>,
}

impl CheckRun {
    fn suite(&self) -> Option<i64> {
        self.check_suite.as_ref().map(|suite| suite.id)
    }

    fn app_slug(&self) -> Option<&str> {
        self.app.as_ref().and_then(|app| app.slug.as_deref())
    }
}

#[derive(Deserialize)]
struct CheckRunsPage {
    check_runs: Vec<CheckRun>,
}

#[derive(Deserialize)]
struct Status {
    id: Id,
    context: String,
    state: String,
}

#[derive(Debug, Clone, Deserialize)]
struct WorkflowRun {
    id: Id,
    head_sha: String,
    check_suite_id: Option<i64>,
    run_attempt: u64,
    status: String,
    conclusion: Option<String>,
    workflow_id: i64,
}

#[derive(Deserialize)]
struct WorkflowRunsPage {
    total_count: u64,
    workflow_runs: Vec<WorkflowRun>,
}

async fn read_workflow_runs(
    api: &Api,
    repo_url: &str,
    revision: &str,
) -> Result<Vec<WorkflowRun>, Fault> {
    api.pages_with(
        &format!(
            "{repo_url}/actions/runs?head_sha={}",
            encode_component(revision)
        ),
        |value| {
            let page: WorkflowRunsPage = shape(value)?;
            // GitHub caps filtered workflow-run searches at 1,000 results.
            if page.total_count > 1000 {
                return Err(Fault::plain(
                    "Workflow-run search exceeds the GitHub 1,000-result limit",
                ));
            }
            Ok(page.workflow_runs)
        },
    )
    .await
}

fn check_run_observation(run: &CheckRun, rerun: Option<RerunGroup>) -> CheckObservation {
    let native_result = run.conclusion.clone();
    let result = check_result(native_result.as_deref());
    let phase = check_phase(&run.status);
    let state = if phase == "pending" || phase == "running" {
        CheckState::Pending
    } else {
        match (&result, run.status.as_str()) {
            (Some(result), "completed") => concluded_state(result),
            _ => CheckState::Unknown,
        }
    };
    CheckObservation {
        unit: CheckUnit {
            kind: CheckUnitKind::Check,
            id: run.id.to_string(),
            name: run.name.clone(),
        },
        native_state: run.status.clone(),
        phase: phase.to_owned(),
        native_result,
        result,
        state,
        rerun: Some(rerun),
    }
}

fn status_observation(status: &Status) -> CheckObservation {
    let state = match status.state.as_str() {
        "pending" => CheckState::Pending,
        "success" => CheckState::Green,
        "failure" | "error" => CheckState::Red,
        _ => CheckState::Unknown,
    };
    CheckObservation {
        unit: CheckUnit {
            kind: CheckUnitKind::CommitStatus,
            id: status.id.to_string(),
            name: status.context.clone(),
        },
        native_state: status.state.clone(),
        phase: check_phase(&status.state).to_owned(),
        native_result: Some(status.state.clone()),
        result: match status.state.as_str() {
            "pending" => None,
            "error" => check_result(Some("failure")),
            other => check_result(Some(other)),
        },
        state,
        rerun: Some(None),
    }
}

/// The one Actions run a check run belongs to on `revision`, when exactly one claims its
/// suite.
fn workflow_of<'a>(
    workflows: &'a [WorkflowRun],
    revision: &str,
    run: &CheckRun,
) -> Option<&'a WorkflowRun> {
    let suite = run.suite()?;
    let mut associated = workflows
        .iter()
        .filter(|workflow| workflow.head_sha == revision && workflow.check_suite_id == Some(suite));
    let first = associated.next()?;
    associated.next().is_none().then_some(first)
}

/// GitHub's `filter=latest` is per check suite, so a commit with two suites of one workflow
/// (a cancelled run and its replacement) lists every job twice. A check is a name within one
/// Actions workflow, or within one other app; only the suite holding its newest run counts.
/// Check-run ids grow with creation, so a rerun of an older suite becomes the newest again.
/// Runs whose workflow cannot be identified stay scoped to their own suite, so they are never
/// hidden by another suite's result.
fn latest_check_runs<'a>(
    runs: &'a [CheckRun],
    workflows: &[WorkflowRun],
    revision: &str,
) -> Vec<&'a CheckRun> {
    let key = |run: &CheckRun| -> String {
        if let Some(workflow) = workflow_of(workflows, revision, run) {
            return format!("workflow:{}:{}", workflow.workflow_id, run.name);
        }
        match run.app_slug() {
            Some(app) if !app.is_empty() && app != "github-actions" => {
                format!("app:{app}:{}", run.name)
            }
            _ => match run.suite() {
                Some(suite) => format!("suite:{suite}:{}", run.name),
                None => format!("suite:null:{}", run.name),
            },
        }
    };
    let mut newest: HashMap<String, &CheckRun> = HashMap::new();
    for run in runs {
        let current = newest.entry(key(run)).or_insert(run);
        if run.id > current.id {
            *current = run;
        }
    }
    // Same-name runs inside the newest suite are distinct units and all survive.
    runs.iter()
        .filter(|run| {
            newest
                .get(&key(run))
                .is_some_and(|newest| newest.suite() == run.suite())
        })
        .collect()
}

struct Checks {
    units: Vec<CheckObservation>,
    summary: CheckSummary,
    approval_pending: bool,
    runs_pending: bool,
}

/// The newest run of every check and the latest status per context on `revision`, with each
/// run's rerun group.
async fn read_commit_checks(api: &Api, repo: &RepoRef, revision: &str) -> Result<Checks, Fault> {
    let repo_url = api.loc(repo)?.repo_url();
    let at = encode_component(revision);
    // Actions runs are read before the checks, so a run this read saw completed has every job
    // of it in the check read. Read together, a run could complete between the two reads, and
    // its last job's check would be missing while `runs_pending` already says finished.
    let workflows = read_workflow_runs(api, &repo_url, revision).await?;
    let runs: Vec<CheckRun> = api
        .pages_with(
            &format!("{repo_url}/commits/{at}/check-runs?filter=latest"),
            |value| Ok(shape::<CheckRunsPage>(value)?.check_runs),
        )
        .await?;
    let all_statuses: Vec<Status> = api
        .pages(&format!("{repo_url}/commits/{at}/statuses"))
        .await?;
    // GitHub returns statuses newest first. Context names are case-insensitive, so the first
    // row for each folded context is the authoritative latest status unit.
    let mut contexts: Vec<String> = Vec::new();
    let statuses: Vec<&Status> = all_statuses
        .iter()
        .filter(|status| {
            let context = status.context.to_lowercase();
            if contexts.contains(&context) {
                return false;
            }
            contexts.push(context);
            true
        })
        .collect();
    let mut units: Vec<CheckObservation> = latest_check_runs(&runs, &workflows, revision)
        .into_iter()
        .map(|run| {
            let rerun = workflow_of(&workflows, revision, run)
                .filter(|_| {
                    run.app_slug() == Some("github-actions")
                        && run.head_sha.as_deref() == Some(revision)
                })
                .map(|workflow| RerunGroup {
                    id: workflow.id.to_string(),
                    attempt: workflow.run_attempt,
                });
            check_run_observation(run, rerun)
        })
        .collect();
    units.extend(statuses.into_iter().map(status_observation));
    let on_revision = |run: &&WorkflowRun| run.head_sha == revision;
    let approval_pending = workflows
        .iter()
        .filter(on_revision)
        .any(|run| run.conclusion.as_deref() == Some("action_required"))
        || units
            .iter()
            .any(|unit| unit.result.as_deref() == Some("action_required"));
    // A queued run may have no check run yet, and a run waiting for approval has not run its
    // jobs, so the units alone can read as finished. Check suites of other apps are not read:
    // GitHub leaves a suite queued forever for an installed app that reports no check.
    let runs_pending = workflows.iter().filter(on_revision).any(|run| {
        run.status != "completed" || run.conclusion.as_deref() == Some("action_required")
    });
    Ok(Checks {
        summary: summarize(&units),
        units,
        approval_pending,
        runs_pending,
    })
}

#[derive(Deserialize)]
struct Rule {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    parameters: Option<Value>,
}

#[derive(Deserialize)]
struct RequiredContext {
    context: String,
}

#[derive(Deserialize)]
struct StatusParameters {
    required_status_checks: Vec<RequiredContext>,
}

#[derive(Deserialize)]
struct ClassicChecks {
    #[serde(default)]
    enforcement_level: Option<String>,
    #[serde(default)]
    contexts: Option<Vec<String>>,
    #[serde(default)]
    checks: Option<Vec<RequiredContext>>,
}

#[derive(Deserialize)]
struct Protection {
    #[serde(default)]
    required_status_checks: Option<ClassicChecks>,
}

#[derive(Deserialize)]
struct Branch {
    protected: Option<bool>,
    #[serde(default)]
    protection: Option<Protection>,
}

/// The contexts `branch` requires: its rulesets and its classic protection.
async fn required_contexts(api: &Api, repo: &RepoRef, branch: &str) -> Result<Vec<String>, Fault> {
    let repo_url = api.loc(repo)?.repo_url();
    let at = encode_component(branch);
    // Active rules on the branch, inherited ones included.
    let rules_url = format!("{repo_url}/rules/branches/{at}");
    let branch_url = format!("{repo_url}/branches/{at}");
    let (rules, classic) = tokio::join!(
        api.pages::<Rule>(&rules_url),
        api.get_as::<Branch>(&branch_url)
    );
    let classic = classic?;
    let rules = match rules {
        Err(fault)
            if classic.protected == Some(false)
                && fault.error.message == super::api::RULES_NOT_OFFERED =>
        {
            Vec::new()
        }
        other => other?,
    };
    let mut contexts: Vec<String> = Vec::new();
    let mut add = |context: String| {
        if !contexts.contains(&context) {
            contexts.push(context);
        }
    };
    for rule in rules {
        if rule.kind != "required_status_checks" {
            continue;
        }
        let parameters: StatusParameters = shape(rule.parameters.unwrap_or(Value::Null))?;
        for required in parameters.required_status_checks {
            add(required.context);
        }
    }
    if let Some(protection) = classic
        .protection
        .and_then(|protection| protection.required_status_checks)
        && protection.enforcement_level.as_deref() != Some("off")
    {
        for context in protection.contexts.unwrap_or_default() {
            add(context);
        }
        for check in protection.checks.unwrap_or_default() {
            add(check.context);
        }
    }
    Ok(contexts)
}

/// The contexts the branch requires, or why they are unknown: either policy read failed for
/// any reason or took longer than `deadline`. With either unread the required set is not
/// known, and reading it as empty would settle a commit before a required check has
/// reported. Only settlement reads `required`, so unknown never costs a caller of
/// `checks.state` its checks.
async fn read_required_contexts(
    api: &Api,
    repo: &RepoRef,
    branch: &str,
    deadline: Duration,
) -> Result<Vec<String>, String> {
    match tokio::time::timeout(deadline, required_contexts(api, repo, branch)).await {
        Ok(Ok(contexts)) => Ok(contexts),
        Ok(Err(fault)) => Err(fault.error.message),
        Err(_) => Err(format!(
            "the branch policy read did not answer within {} ms",
            deadline.as_millis()
        )),
    }
}

/// The required set for `units`: the units each required context names, and a pending unit
/// for each context that has not reported, named as GitHub's checks page names it,
/// `expected`. A context names check runs by exact name and commit statuses by case-folded
/// context, as GitHub matches them. A required check's app is not matched: a check of that
/// name from another app counts.
fn required_set(contexts: &[String], units: &[CheckObservation]) -> CheckSet {
    let mut required = Vec::new();
    for context in contexts {
        let named: Vec<&CheckObservation> = units
            .iter()
            .filter(|unit| match unit.unit.kind {
                CheckUnitKind::Check => unit.unit.name == *context,
                CheckUnitKind::CommitStatus => {
                    unit.unit.name.to_lowercase() == context.to_lowercase()
                }
            })
            .collect();
        if named.is_empty() {
            required.push(CheckObservation {
                unit: CheckUnit {
                    kind: CheckUnitKind::Check,
                    id: context.clone(),
                    name: context.clone(),
                },
                native_state: "expected".to_owned(),
                phase: "pending".to_owned(),
                native_result: None,
                result: None,
                state: CheckState::Pending,
                rerun: None,
            });
        } else {
            required.extend(named.into_iter().cloned());
        }
    }
    CheckSet {
        summary: summarize(&required),
        units: required,
    }
}

/// `checks.state`: the checks of a pull request at its head, or at `revision`, with the set
/// its base branch requires.
pub(crate) async fn state(
    api: &Api,
    item: &ItemRef,
    revision: Option<&str>,
    policy_deadline: Duration,
) -> Result<ChecksState, Fault> {
    let repo_url = api.loc(&item.repo)?.repo_url();
    let pull: PullForChecks = api
        .get_as(&format!("{repo_url}/pulls/{}", item.number))
        .await?;
    let revision = revision.unwrap_or(&pull.head.sha).to_owned();
    let (checks, policy) = tokio::join!(
        read_commit_checks(api, &item.repo, &revision),
        read_required_contexts(api, &item.repo, &pull.base.branch, policy_deadline)
    );
    let checks = checks?;
    let (required, required_unknown_reason) = match policy {
        Ok(contexts) => (Some(required_set(&contexts, &checks.units)), None),
        Err(reason) => (None, Some(reason)),
    };
    Ok(ChecksState {
        units: checks.units,
        summary: checks.summary,
        item: item.clone(),
        revision,
        required,
        required_unknown_reason,
        approval_pending: checks.approval_pending,
        runs_pending: checks.runs_pending,
    })
}

async fn default_branch_head(api: &Api, repo: &RepoRef) -> Result<Option<(String, String)>, Fault> {
    #[derive(Deserialize)]
    struct Target {
        oid: String,
    }
    #[derive(Deserialize)]
    struct DefaultBranch {
        name: String,
        target: Target,
    }
    #[derive(Deserialize)]
    struct Repository {
        #[serde(rename = "defaultBranchRef")]
        default_branch: Option<DefaultBranch>,
    }
    #[derive(Deserialize)]
    struct Document {
        repository: Option<Repository>,
    }
    let loc = api.loc(repo)?;
    let data = api
        .graphql(
            "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){defaultBranchRef{name target{oid}}}}",
            json!({ "owner": loc.owner, "name": loc.name }),
        )
        .await?;
    Ok(shape::<Document>(data)?
        .repository
        .and_then(|repository| repository.default_branch)
        .map(|branch| (branch.name, branch.target.oid)))
}

/// `checks.commit`: the checks on one commit, or on the default branch's head.
pub(crate) async fn commit(
    api: &Api,
    repo: &RepoRef,
    at: &CommitSelector,
) -> Result<CommitChecks, Fault> {
    let (branch, revision) = match at {
        CommitSelector::Revision { revision } => (None, revision.clone()),
        CommitSelector::DefaultBranch => match default_branch_head(api, repo).await? {
            Some((branch, revision)) => (Some(branch), revision),
            None => {
                return Err(Fault::new(
                    ErrorKind::NotFound,
                    format!("{} reports no default branch", repo.path),
                    true,
                ));
            }
        },
    };
    let checks = read_commit_checks(api, repo, &revision).await?;
    Ok(CommitChecks {
        units: checks.units,
        summary: checks.summary,
        repo: repo.clone(),
        branch,
        revision,
        approval_pending: checks.approval_pending,
        runs_pending: checks.runs_pending,
    })
}

/// The end of `bytes` within `cap`. When bytes before it were dropped, here or by the caller
/// (`cut`), it starts on a character rather than inside one.
fn utf8_tail(bytes: &[u8], cap: usize, cut: bool) -> &[u8] {
    let mut start = bytes.len().saturating_sub(cap);
    if start == 0 && !cut {
        return bytes;
    }
    while start < bytes.len() && (bytes[start] & 0xc0) == 0x80 {
        start += 1;
    }
    &bytes[start..]
}

/// The last `cap` bytes of a body and its whole size, read without holding the whole.
async fn read_tail(mut response: reqwest::Response, cap: usize) -> Result<(Vec<u8>, u64), Fault> {
    let mut kept: VecDeque<Vec<u8>> = VecDeque::new();
    let mut size = 0usize;
    let mut total = 0u64;
    loop {
        let chunk = response.chunk().await.map_err(|_| {
            Fault::new(
                ErrorKind::Unavailable,
                "GitHub log download was cut off",
                false,
            )
        })?;
        let Some(chunk) = chunk else { break };
        size += chunk.len();
        total += u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        kept.push_back(chunk.to_vec());
        while kept.len() > 1 && kept.front().is_some_and(|first| size - first.len() >= cap) {
            if let Some(first) = kept.pop_front() {
                size -= first.len();
            }
        }
    }
    let joined: Vec<u8> = kept.into_iter().flatten().collect();
    let cut = total > u64::try_from(size).unwrap_or(u64::MAX);
    Ok((utf8_tail(&joined, cap, cut).to_vec(), total))
}

/// The signed log URL's answer. Nothing about the URL is repeated in a failure.
async fn download(api: &Api, url: &str) -> Result<reqwest::Response, Fault> {
    let response = api
        .download(url)
        .await
        .map_err(|_| Fault::new(ErrorKind::Unavailable, "GitHub log download failed", false))?;
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status().as_u16();
    Err(Fault {
        error: ForgeError {
            kind: if status >= 500 {
                ErrorKind::Unavailable
            } else {
                ErrorKind::ForgeError
            },
            message: format!("GitHub log download failed with HTTP {status}"),
            status: Some(status),
        },
        definitive: false,
    })
}

/// A job's log. GitHub answers with a redirect to a short-lived signed URL. That URL is
/// itself a credential, so it is fetched without the token and never reaches an error message.
async fn job_log(api: &Api, url: &str, cap: usize) -> Result<CheckLog, Fault> {
    let answer = api.send_unfollowed(url).await?;
    let status = answer.status().as_u16();
    // A job still running has no log yet, and GitHub deletes a log when its retention ends.
    if status == 404 || status == 410 {
        return Ok(CheckLog::None {
            reason: "log_unavailable".to_owned(),
        });
    }
    let signed = if status == 302 {
        answer
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|location| location.to_str().ok())
            .map(str::to_owned)
    } else {
        None
    };
    let body = match signed {
        Some(signed) => download(api, &signed).await?,
        None if answer.status().is_success() => answer,
        None => return Err(response_error(status, answer.headers())),
    };
    let (tail, total) = read_tail(body, cap).await?;
    // Bytes that are not UTF-8 decode to a longer replacement character, so the decoded text
    // is held to the cap as well.
    let decoded = String::from_utf8_lossy(&tail).into_owned();
    let text = String::from_utf8_lossy(utf8_tail(decoded.as_bytes(), cap, false)).into_owned();
    Ok(CheckLog::Text {
        truncated: total > u64::try_from(tail.len()).unwrap_or(u64::MAX)
            || text.len() < decoded.len(),
        text,
        total_bytes: total,
    })
}

/// `checks.logs`: the end of one check unit's log. Only a GitHub Actions check run has a log,
/// and its check-run id is its job id.
pub(crate) async fn logs(
    api: &Api,
    repo: &RepoRef,
    unit: &CheckUnit,
    max_bytes: Option<u64>,
) -> Result<ChecksLogs, Fault> {
    #[derive(Deserialize)]
    struct RunApp {
        #[serde(default)]
        app: Option<App>,
    }
    let answer = |log: CheckLog| ChecksLogs {
        repo: repo.clone(),
        unit: unit.clone(),
        log,
    };
    let no_log = || CheckLog::None {
        reason: "unit_has_no_log".to_owned(),
    };
    // A commit status is a state and a link; GitHub holds no log for it.
    if unit.kind != CheckUnitKind::Check {
        return Ok(answer(no_log()));
    }
    let repo_url = api.loc(repo)?.repo_url();
    let id = encode_component(&unit.id);
    let run: RunApp = api.get_as(&format!("{repo_url}/check-runs/{id}")).await?;
    // Another app's check run reports through its own output, not a job log.
    if run.app.and_then(|app| app.slug).as_deref() != Some("github-actions") {
        return Ok(answer(no_log()));
    }
    let cap = usize::try_from(max_bytes.unwrap_or(CHECKS_LOGS_DEFAULT_BYTES)).unwrap_or(usize::MAX);
    let log = job_log(api, &format!("{repo_url}/actions/jobs/{id}/logs"), cap).await?;
    Ok(answer(log))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(id: i64, name: &str, suite: i64, app: &str) -> CheckRun {
        CheckRun {
            id,
            name: name.to_owned(),
            status: "completed".to_owned(),
            conclusion: Some("success".to_owned()),
            head_sha: Some("abc".to_owned()),
            check_suite: Some(Suite { id: suite }),
            app: Some(App {
                slug: Some(app.to_owned()),
            }),
        }
    }

    fn workflow(id: i64, suite: i64, workflow_id: i64) -> WorkflowRun {
        WorkflowRun {
            id: Id::Number(id),
            head_sha: "abc".to_owned(),
            check_suite_id: Some(suite),
            run_attempt: 1,
            status: "completed".to_owned(),
            conclusion: Some("success".to_owned()),
            workflow_id,
        }
    }

    #[test]
    fn keeps_only_the_suite_that_holds_a_checks_newest_run() {
        // Two suites of one workflow: the cancelled run and its replacement.
        let runs = vec![
            run(1, "build", 10, "github-actions"),
            run(2, "test", 10, "github-actions"),
            run(3, "build", 11, "github-actions"),
            run(4, "test", 11, "github-actions"),
            // Another app's check, in its own suite, survives beside them.
            run(5, "lint", 12, "other-app"),
        ];
        let workflows = vec![workflow(100, 10, 7), workflow(101, 11, 7)];
        let kept: Vec<i64> = latest_check_runs(&runs, &workflows, "abc")
            .iter()
            .map(|run| run.id)
            .collect();
        assert_eq!(kept, vec![3, 4, 5]);
    }

    #[test]
    fn classifies_check_runs_and_statuses() {
        let mut queued = run(1, "build", 10, "github-actions");
        queued.status = "queued".to_owned();
        queued.conclusion = None;
        let observed = check_run_observation(&queued, None);
        assert_eq!(
            (observed.phase.as_str(), observed.state),
            ("pending", CheckState::Pending)
        );
        let mut odd = run(2, "build", 10, "github-actions");
        odd.conclusion = Some("mystery".to_owned());
        let observed = check_run_observation(&odd, None);
        assert_eq!(observed.result.as_deref(), Some("unknown"));
        assert_eq!(observed.state, CheckState::Unknown);
        let mut gated = run(3, "build", 10, "github-actions");
        gated.conclusion = Some("action_required".to_owned());
        assert_eq!(check_run_observation(&gated, None).state, CheckState::Gated);
        let status = Status {
            id: Id::Number(9),
            context: "ci/legacy".to_owned(),
            state: "error".to_owned(),
        };
        let observed = status_observation(&status);
        assert_eq!(observed.result.as_deref(), Some("failure"));
        assert_eq!(observed.native_result.as_deref(), Some("error"));
        assert_eq!(observed.state, CheckState::Red);
    }

    #[test]
    fn a_required_context_that_has_not_reported_is_a_pending_unit() {
        let units = vec![check_run_observation(
            &run(1, "build", 10, "github-actions"),
            None,
        )];
        let set = required_set(&["build".to_owned(), "deploy".to_owned()], &units);
        assert_eq!(set.units.len(), 2);
        assert_eq!(set.units[1].native_state, "expected");
        assert_eq!(set.units[1].rerun, None);
        assert_eq!(set.summary.state, CheckState::Pending);
        assert_eq!(required_set(&[], &units).summary.state, CheckState::None);
    }

    #[test]
    fn a_tail_starts_on_a_character() {
        let text = "aé€b".as_bytes();
        assert_eq!(utf8_tail(text, 100, false), text);
        // Cutting inside the three-byte euro sign moves on to the next character.
        assert_eq!(utf8_tail(text, 3, false), "b".as_bytes());
        assert_eq!(utf8_tail(text, 4, false), "€b".as_bytes());
        assert_eq!(utf8_tail(&text[1..], 100, true), "é€b".as_bytes());
        assert_eq!(utf8_tail(&text[2..], 100, true), "€b".as_bytes());
    }
}
