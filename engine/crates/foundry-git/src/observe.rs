use std::collections::{HashMap, HashSet};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::checkouts::SharedWorktrees;
use crate::error::{Error, Result};
use crate::git::READ;
use crate::naming::{hex, sha256_hex};

/// Where manifests go inside a run's artifacts folder. The reference's path, kept so a
/// stored pointer reads the same.
const MANIFEST_DIR: &str = ".foundry/checkout";
/// The `type` of a pointer to a file in a run's artifacts, as the reference writes it.
const ARTIFACT_POINTER_TYPE: &str = "foundry_artifact";
/// The version of the manifest file's shape.
const MANIFEST_VERSION: u32 = 1;
/// How many times a sample is retried while `HEAD` moves under it.
const HEAD_READ_ATTEMPTS: usize = 3;

const STATUS_ARGS: [&str; 8] = [
    "status",
    "--porcelain=v2",
    "-z",
    "--branch",
    "--no-ahead-behind",
    "--untracked-files=all",
    "--no-renames",
    "--ignore-submodules=none",
];

/// What the engine saw in a checkout, as stored on a run (its `checkout` baseline).
// One value per sample, never held in bulk: boxing the large variant would only make it
// harder to match on.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CheckoutObservation {
    /// A git checkout.
    Git {
        /// When it was sampled: UTC, to the millisecond.
        #[serde(rename = "sampledAt")]
        sampled_at: String,
        /// The commit `HEAD` is on; `None` on a branch with no commit yet.
        commit: Option<String>,
        /// That commit's tree, never a tree of the modified working tree.
        tree: Option<String>,
        /// The commit a new branch was cut from, recorded only for the run whose start cut
        /// it. It is never inferred from a base branch or a merge base.
        #[serde(
            rename = "cutFromCommit",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        cut_from_commit: Option<String>,
        /// Whether the working tree equals the commit.
        worktree: WorktreeState,
    },
    /// No git repository encloses the folder.
    NotGit {
        /// When it was sampled.
        #[serde(rename = "sampledAt")]
        sampled_at: String,
    },
    /// The checkout could not be read.
    Unavailable {
        /// When it was sampled.
        #[serde(rename = "sampledAt")]
        sampled_at: String,
        /// Why.
        reason: UnavailableReason,
    },
}

/// Why a checkout could not be observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    /// A repository is there but a read failed, or `HEAD` kept moving while it was read.
    GitFailed,
    /// The reference's reason for a checkout inside a container; this engine never gives it.
    UnsupportedBackend,
    /// The reference's reason for a failed container probe; this engine never gives it.
    ProbeFailed,
}

/// A working tree against its commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WorktreeState {
    /// Nothing differs from the commit and nothing is untracked.
    Clean,
    /// Something differs. The paths are in a manifest file, never inline.
    Dirty {
        /// `incomplete` when a path could not be identified: such an observation never
        /// proves two checkouts equal.
        content: ManifestContent,
        /// Paths with a change in the index.
        staged: u64,
        /// Paths with a change in the working tree.
        unstaged: u64,
        /// Untracked files.
        untracked: u64,
        /// Where the manifest is.
        manifest: ManifestRef,
    },
}

/// Whether every path of a manifest was identified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManifestContent {
    /// Every path has a content id.
    Complete,
    /// At least one path could not be identified.
    Incomplete,
}

/// A manifest file in a run's artifacts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRef {
    /// Where the file is.
    pub pointer: ArtifactPointer,
    /// The sha256 of the file's exact bytes.
    pub sha256: String,
    /// How many paths it lists.
    pub entries: u64,
}

/// A file in a run's artifacts folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactPointer {
    /// Always `foundry_artifact`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The run whose artifacts hold the file.
    pub run_id: String,
    /// The file's path below that run's artifacts folder.
    pub path: String,
}

/// A sample whose manifest, if any, is not written yet. [`record_sample`] turns it into the
/// observation to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutSample {
    /// No git repository encloses the folder.
    NotGit {
        /// When it was sampled.
        sampled_at: String,
    },
    /// The checkout could not be read.
    Unavailable {
        /// When it was sampled.
        sampled_at: String,
        /// Why.
        reason: UnavailableReason,
    },
    /// A git checkout.
    Git {
        /// When it was sampled.
        sampled_at: String,
        /// The commit `HEAD` is on; `None` on a branch with no commit yet.
        commit: Option<String>,
        /// That commit's tree.
        tree: Option<String>,
        /// The working tree against that commit.
        worktree: SampledWorktree,
    },
}

/// The working tree of a sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SampledWorktree {
    /// Nothing differs from the commit.
    Clean,
    /// Something differs.
    Dirty {
        /// Paths with a change in the index.
        staged: u64,
        /// Paths with a change in the working tree.
        unstaged: u64,
        /// Untracked files.
        untracked: u64,
        /// The paths that differ.
        manifest: CheckoutManifest,
    },
}

/// The file a dirty observation points at: the paths that differ from the commit, sorted by
/// their raw bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckoutManifest {
    /// The shape's version.
    pub version: u32,
    /// The repository's hash.
    #[serde(rename = "objectFormat")]
    pub object_format: ObjectFormat,
    /// The commit the paths differ from.
    pub commit: Option<String>,
    /// One entry per path.
    pub entries: Vec<ManifestEntry>,
}

/// The hash a repository names its objects with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ObjectFormat {
    /// SHA-1, git's default.
    Sha1,
    /// SHA-256.
    Sha256,
}

/// One path that differs from the commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManifestEntry {
    /// The path, relative to the top of the working tree.
    pub path: CheckoutPath,
    /// What is at that path.
    #[serde(flatten)]
    pub content: EntryContent,
}

/// A path exactly as git reported it. One whose bytes are not UTF-8 is carried as base64
/// rather than decoded into a different name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum CheckoutPath {
    /// A UTF-8 path.
    Text(String),
    /// Any other path.
    Bytes {
        /// Its bytes, base64-encoded.
        base64: String,
    },
}

/// What a manifest says about a path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryContent {
    /// A regular file. `blob` is the id git would give its content if it were committed.
    File {
        /// `100644` or `100755`.
        mode: String,
        /// The content's object id.
        blob: String,
    },
    /// A symbolic link. `blob` is the id of its target text, as git stores it.
    Symlink {
        /// `120000`.
        mode: String,
        /// The target's object id.
        blob: String,
    },
    /// A submodule, at the commit it has checked out.
    Gitlink {
        /// `160000`.
        mode: String,
        /// The submodule's commit.
        commit: String,
    },
    /// The commit has the path and the working tree does not.
    Absent,
    /// The path could not be identified.
    Incomplete {
        /// Why.
        reason: IncompleteReason,
    },
}

/// Why a path of a manifest has no content id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IncompleteReason {
    /// A submodule with changes of its own.
    DirtySubmodule,
    /// Neither a regular file nor a link.
    SpecialFile,
    /// It could not be read.
    Unreadable,
    /// It changed while the checkout was being read.
    ChangedWhileObserving,
}

/// Where a run's result holds: at a commit, or at none and why. Stored as the reference
/// stores it: `{ "held": true, "commit": ... }` or `{ "held": false, "reason": ... }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "ResultCommitRecord", try_from = "ResultCommitRecord")]
pub enum ResultCommit {
    /// The result holds at this commit.
    Held {
        /// The commit.
        commit: String,
    },
    /// The result holds at no commit.
    NotHeld {
        /// Why.
        reason: NotHeldReason,
    },
}

/// Why a result holds at no commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotHeldReason {
    /// The working tree held changes no commit keeps.
    Dirty,
    /// The run did not work in a git checkout.
    NotGit,
    /// The checkout could not be read.
    Unavailable,
    /// The branch has no commit yet.
    Unborn,
    /// `HEAD` moved after the result was given.
    Moved,
    /// Other nodes ran beside the one that gave the result.
    Concurrent,
    /// The checkout was not observed when the result was given.
    Unobserved,
}

#[derive(Serialize, Deserialize)]
struct ResultCommitRecord {
    held: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<NotHeldReason>,
}

impl From<ResultCommit> for ResultCommitRecord {
    fn from(value: ResultCommit) -> Self {
        match value {
            ResultCommit::Held { commit } => Self {
                held: true,
                commit: Some(commit),
                reason: None,
            },
            ResultCommit::NotHeld { reason } => Self {
                held: false,
                commit: None,
                reason: Some(reason),
            },
        }
    }
}

impl TryFrom<ResultCommitRecord> for ResultCommit {
    type Error = String;

    fn try_from(record: ResultCommitRecord) -> std::result::Result<Self, String> {
        match (record.held, record.commit, record.reason) {
            (true, Some(commit), _) => Ok(Self::Held { commit }),
            (false, _, Some(reason)) => Ok(Self::NotHeld { reason }),
            (true, None, _) => Err("a held result names its commit".to_owned()),
            (false, _, None) => Err("a result held at no commit says why".to_owned()),
        }
    }
}

/// A checkout observed at one instant: its sample and its mark ([`crate::Checkouts::mark`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// What the checkout held.
    pub sample: CheckoutSample,
    /// The fingerprint of every move `HEAD` has made; `None` when the moves cannot be seen.
    pub mark: Option<String>,
}

/// What was seen when the node that gives a run's result completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReturnsObservation {
    /// The checkout then. The mark is read before the sample here and after it at the run's
    /// completion, so the two marks bracket both samples.
    Observed(Observed),
    /// Other nodes ran beside it, so the checkout it ended on may not be its own.
    Concurrent,
}

/// Where a result holds by one sample: at the commit only when the checkout is a clean git
/// checkout (`resultCommitFromSample`). A check that passed with an uncommitted file present
/// did not pass at the commit.
pub fn result_commit_from_sample(sample: &CheckoutSample) -> ResultCommit {
    let not_held = |reason| ResultCommit::NotHeld { reason };
    match sample {
        CheckoutSample::NotGit { .. } => not_held(NotHeldReason::NotGit),
        CheckoutSample::Unavailable { .. } => not_held(NotHeldReason::Unavailable),
        CheckoutSample::Git { commit: None, .. } => not_held(NotHeldReason::Unborn),
        CheckoutSample::Git {
            worktree: SampledWorktree::Dirty { .. },
            ..
        } => not_held(NotHeldReason::Dirty),
        CheckoutSample::Git {
            commit: Some(commit),
            worktree: SampledWorktree::Clean,
            ..
        } => ResultCommit::Held {
            commit: commit.clone(),
        },
    }
}

/// The commit a completing run's result holds at: the clean checkout its result node
/// completed on, only when nothing moved `HEAD` from then until the run completed
/// (`heldThroughCompletion`). A node that commits after the result was given moves the
/// checkout off the commit that was judged, so the result holds at none.
pub fn held_through_completion(
    at_returns: Option<&ReturnsObservation>,
    end: &Observed,
) -> ResultCommit {
    let not_held = |reason| ResultCommit::NotHeld { reason };
    let at_returns = match at_returns {
        None => return not_held(NotHeldReason::Unobserved),
        Some(ReturnsObservation::Concurrent) => return not_held(NotHeldReason::Concurrent),
        Some(ReturnsObservation::Observed(observed)) => observed,
    };
    let given = result_commit_from_sample(&at_returns.sample);
    let ResultCommit::Held {
        commit: given_commit,
    } = &given
    else {
        return given;
    };
    let ended = result_commit_from_sample(&end.sample);
    let ResultCommit::Held {
        commit: ended_commit,
    } = &ended
    else {
        return ended;
    };
    let (Some(mark_then), Some(mark_now)) = (&at_returns.mark, &end.mark) else {
        return not_held(NotHeldReason::Unobserved);
    };
    if ended_commit == given_commit && mark_then == mark_now {
        given
    } else {
        not_held(NotHeldReason::Moved)
    }
}

/// For a run that takes no path lock (a workflow that declares it never changes its
/// checkout): its result holds only at the commit it started on, and only when `HEAD` never
/// moved since it began (`heldSinceStart`). Another run may move its checkout to another
/// commit and back while it judges; the commits then read equal and the marks do not.
pub fn held_since_start(
    given: ResultCommit,
    baseline: Option<&CheckoutObservation>,
    start_mark: Option<&str>,
    end_mark: Option<&str>,
) -> ResultCommit {
    let ResultCommit::Held { commit } = &given else {
        return given;
    };
    let not_held = |reason| ResultCommit::NotHeld { reason };
    let (Some(CheckoutObservation::Git { commit: start, .. }), Some(start_mark), Some(end_mark)) =
        (baseline, start_mark, end_mark)
    else {
        return not_held(NotHeldReason::Unobserved);
    };
    if start.as_deref() == Some(commit.as_str()) && start_mark == end_mark {
        given
    } else {
        not_held(NotHeldReason::Moved)
    }
}

/// The clean commit a checkout ended on, whatever the result holds at: a run's change is
/// measured there (`endCommit` in `sampleResultCommit`).
pub fn end_commit(end: &CheckoutSample) -> Option<String> {
    match result_commit_from_sample(end) {
        ResultCommit::Held { commit } => Some(commit),
        ResultCommit::NotHeld { .. } => None,
    }
}

/// Write a sample's manifest under the run's artifacts and return the observation to store
/// (`recordCheckoutSample`). The file is named by its own sha256 and written before the
/// observation that points at it exists, so a stored pointer always names a complete file.
/// `cut_from` is the commit a new branch was cut from, for the run whose start cut it.
pub fn record_sample(
    sample: CheckoutSample,
    run_id: &str,
    artifacts_dir: &Path,
    cut_from: Option<&str>,
) -> Result<CheckoutObservation> {
    let (sampled_at, commit, tree, worktree) = match sample {
        CheckoutSample::NotGit { sampled_at } => {
            return Ok(CheckoutObservation::NotGit { sampled_at });
        }
        CheckoutSample::Unavailable { sampled_at, reason } => {
            return Ok(CheckoutObservation::Unavailable { sampled_at, reason });
        }
        CheckoutSample::Git {
            sampled_at,
            commit,
            tree,
            worktree,
        } => (sampled_at, commit, tree, worktree),
    };
    let worktree = match worktree {
        SampledWorktree::Clean => WorktreeState::Clean,
        SampledWorktree::Dirty {
            staged,
            unstaged,
            untracked,
            manifest,
        } => {
            let json = serde_json::to_string(&manifest).map_err(|error| {
                Error::io(
                    "Cannot encode a checkout manifest",
                    std::io::Error::other(error),
                )
            })?;
            let sha256 = sha256_hex(json.as_bytes());
            let relative = format!("{MANIFEST_DIR}/{sha256}.json");
            let absolute = relative
                .split('/')
                .fold(artifacts_dir.to_path_buf(), |path, part| path.join(part));
            if let Some(parent) = absolute.parent() {
                std::fs::create_dir_all(parent).map_err(|source| {
                    Error::io(format!("Cannot create {}", parent.display()), source)
                })?;
            }
            std::fs::write(&absolute, json.as_bytes()).map_err(|source| {
                Error::io(format!("Cannot write {}", absolute.display()), source)
            })?;
            let incomplete = manifest
                .entries
                .iter()
                .any(|entry| matches!(entry.content, EntryContent::Incomplete { .. }));
            WorktreeState::Dirty {
                content: if incomplete {
                    ManifestContent::Incomplete
                } else {
                    ManifestContent::Complete
                },
                staged,
                unstaged,
                untracked,
                manifest: ManifestRef {
                    pointer: ArtifactPointer {
                        kind: ARTIFACT_POINTER_TYPE.to_owned(),
                        run_id: run_id.to_owned(),
                        path: relative,
                    },
                    sha256,
                    entries: manifest.entries.len() as u64,
                },
            }
        }
    };
    Ok(CheckoutObservation::Git {
        sampled_at,
        commit,
        tree,
        cut_from_commit: cut_from.map(str::to_owned),
        worktree,
    })
}

/// One record of `git status --porcelain=v2`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StatusEntry {
    /// The path, as bytes.
    raw: Vec<u8>,
    /// The mode in the working tree; `None` for an untracked path.
    worktree_mode: Option<String>,
    /// The submodule field (`N...` or `S<c><m><u>`); `None` for an untracked path.
    submodule: Option<String>,
    staged: bool,
    unstaged: bool,
    untracked: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Status {
    /// The commit the status compared against, from its `# branch.oid` header: `Some(None)`
    /// on a branch with no commit, `None` when the header is missing.
    commit: Option<Option<String>>,
    entries: Vec<StatusEntry>,
}

struct Head {
    top: PathBuf,
    object_format: ObjectFormat,
    commit: Option<String>,
}

/// What identifies a file between two looks at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Signature {
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    mode: u32,
}

/// A regular file whose content id comes from `git hash-object`.
struct HashCandidate {
    name: String,
    mode: &'static str,
    signature: Signature,
}

enum Classified {
    Entry(ManifestEntry),
    Hash(HashCandidate),
}

impl SharedWorktrees {
    /// Sample the checkout at `cwd` (`sampleCheckout`). Never fails: what cannot be read is
    /// reported in the sample.
    pub(crate) async fn sample_checkout(&self, cwd: &Path) -> CheckoutSample {
        let sampled_at = now();
        if !has_git_marker(cwd) {
            return CheckoutSample::NotGit { sampled_at };
        }
        for _ in 0..HEAD_READ_ATTEMPTS {
            if let Some(sample) = self.sample_git(cwd, &sampled_at).await {
                return sample;
            }
        }
        failed(&sampled_at)
    }

    /// One sample, or `None` when `HEAD` moved between reading the commit and the status, so
    /// the status would describe another commit than the one read.
    async fn sample_git(&self, cwd: &Path, sampled_at: &str) -> Option<CheckoutSample> {
        let Some(head) = self.read_head(cwd).await else {
            return Some(failed(sampled_at));
        };
        // The tree is read from the commit id, not from `HEAD`, so it cannot belong to
        // another commit.
        let tree = match &head.commit {
            None => None,
            Some(commit) => {
                let (code, stdout) = self
                    .read(
                        &head.top,
                        &["rev-parse", "-q", "--verify", &format!("{commit}^{{tree}}")],
                        None,
                    )
                    .await;
                if code != 0 {
                    return Some(failed(sampled_at));
                }
                Some(text(&stdout))
            }
        };
        let (code, status_output) = self.read(&head.top, &STATUS_ARGS, None).await;
        if code != 0 {
            return Some(failed(sampled_at));
        }
        let Some(status) = parse_status(&status_output) else {
            return Some(failed(sampled_at));
        };
        let Some(compared) = &status.commit else {
            return Some(failed(sampled_at));
        };
        // The status header names the commit it compared against. A commit, reset or
        // checkout can move `HEAD` after it was read above; labelling these records with
        // any other commit would be a false observation.
        if *compared != head.commit {
            return None;
        }
        let git = |worktree| CheckoutSample::Git {
            sampled_at: sampled_at.to_owned(),
            commit: head.commit.clone(),
            tree: tree.clone(),
            worktree,
        };
        if status.entries.is_empty() {
            return Some(git(SampledWorktree::Clean));
        }
        let mut entries = self
            .classify_entries(&head.top, head.object_format, &status.entries)
            .await;
        if !self
            .mark_changed_while_observing(&head.top, &status_output, &mut entries)
            .await
        {
            return Some(failed(sampled_at));
        }
        // Byte order, as the reference sorts. Each key is decoded once.
        entries.sort_by_cached_key(|entry| entry.path.bytes());
        let count = |pick: fn(&StatusEntry) -> bool| {
            status.entries.iter().filter(|e| pick(e)).count() as u64
        };
        Some(git(SampledWorktree::Dirty {
            staged: count(|entry| entry.staged),
            unstaged: count(|entry| entry.unstaged),
            untracked: count(|entry| entry.untracked),
            manifest: CheckoutManifest {
                version: MANIFEST_VERSION,
                object_format: head.object_format,
                commit: head.commit.clone(),
                entries,
            },
        }))
    }

    /// Run a read and give its exit status and output; a `git` that could not run is `-1`.
    async fn read(&self, cwd: &Path, args: &[&str], input: Option<Vec<u8>>) -> (i32, Vec<u8>) {
        let mut command = self.git.cmd(args).dir(cwd).timeout(READ);
        if let Some(bytes) = input {
            command = command.input(bytes);
        }
        match command.run().await {
            Ok(output) => (output.code, output.stdout),
            Err(_) => (-1, Vec::new()),
        }
    }

    /// The checkout's top folder, hash and `HEAD` commit, in one call when `HEAD` has one.
    async fn read_head(&self, cwd: &Path) -> Option<Head> {
        let (code, stdout) = self
            .read(
                cwd,
                &[
                    "rev-parse",
                    "--show-toplevel",
                    "--show-object-format",
                    "--verify",
                    "-q",
                    "HEAD^{commit}",
                ],
                None,
            )
            .await;
        if code == 0 {
            let (top, rest) = split_top_level(&stdout, 2)?;
            return Some(Head {
                top,
                object_format: object_format(&rest[0])?,
                commit: Some(rest[1].clone()),
            });
        }
        let (code, stdout) = self
            .read(
                cwd,
                &["rev-parse", "--show-toplevel", "--show-object-format"],
                None,
            )
            .await;
        if code != 0 {
            return None;
        }
        let (top, rest) = split_top_level(&stdout, 1)?;
        let object_format = object_format(&rest[0])?;
        // No commit yet only when `HEAD` names a branch that does not exist; any other
        // failure is a broken read, not an empty repository.
        let (code, symbolic) = self.read(&top, &["symbolic-ref", "-q", "HEAD"], None).await;
        if code != 0 {
            return None;
        }
        let (code, _) = self
            .read(
                &top,
                &["show-ref", "--verify", "-q", &text(&symbolic)],
                None,
            )
            .await;
        (code == 1).then_some(Head {
            top,
            object_format,
            commit: None,
        })
    }

    /// One manifest entry per changed path, in status order, then the hashed files.
    async fn classify_entries(
        &self,
        top: &Path,
        format: ObjectFormat,
        status_entries: &[StatusEntry],
    ) -> Vec<ManifestEntry> {
        let executable_bit = self.honors_executable_bit(top, status_entries).await;
        let mut entries = Vec::new();
        let mut to_hash = Vec::new();
        for entry in one_per_path(status_entries) {
            match self
                .classify_entry(top, format, entry, executable_bit)
                .await
            {
                Classified::Entry(entry) => entries.push(entry),
                Classified::Hash(candidate) => to_hash.push(candidate),
            }
        }
        entries.extend(self.hash_files(top, to_hash).await);
        entries
    }

    /// `core.fileMode` decides only an untracked file's mode, so a checkout without
    /// untracked files never reads it.
    async fn honors_executable_bit(&self, top: &Path, status_entries: &[StatusEntry]) -> bool {
        if !status_entries.iter().any(|entry| entry.untracked) {
            return true;
        }
        let (code, stdout) = self
            .read(
                top,
                &["config", "--type=bool", "--get", "core.fileMode"],
                None,
            )
            .await;
        code != 0 || text(&stdout) != "false"
    }

    async fn classify_entry(
        &self,
        top: &Path,
        format: ObjectFormat,
        entry: &StatusEntry,
        executable_bit: bool,
    ) -> Classified {
        let incomplete = |path: CheckoutPath, reason| {
            Classified::Entry(ManifestEntry {
                path,
                content: EntryContent::Incomplete { reason },
            })
        };
        let path = encode_path(&entry.raw);
        // The path reaches `hash-object` as text, which cannot carry other bytes faithfully.
        let CheckoutPath::Text(name) = &path else {
            return incomplete(path, IncompleteReason::Unreadable);
        };
        let name = name.clone();
        let absolute = top.join(&name);
        let mode = entry.worktree_mode.as_deref();
        if mode == Some("000000") {
            return Classified::Entry(ManifestEntry {
                path,
                content: EntryContent::Absent,
            });
        }
        if mode == Some("160000")
            || entry
                .submodule
                .as_deref()
                .is_some_and(|flags| flags.starts_with('S'))
        {
            return Classified::Entry(ManifestEntry {
                content: self.classify_submodule(&absolute, entry).await,
                path,
            });
        }
        let metadata = match std::fs::symlink_metadata(&absolute) {
            Ok(metadata) => metadata,
            Err(error) => {
                let reason = if error.kind() == std::io::ErrorKind::NotFound {
                    IncompleteReason::ChangedWhileObserving
                } else {
                    IncompleteReason::Unreadable
                };
                return incomplete(path, reason);
            }
        };
        let signature = signature_of(&metadata);
        if mode == Some("120000") || (entry.untracked && metadata.file_type().is_symlink()) {
            return Classified::Entry(ManifestEntry {
                content: self
                    .classify_symlink(top, &absolute, format, signature)
                    .await,
                path,
            });
        }
        if !metadata.is_file() {
            return incomplete(path, IncompleteReason::SpecialFile);
        }
        // A tracked file keeps its index mode; an untracked one takes the executable bit
        // found on disk.
        let executable = if entry.untracked {
            executable_bit && metadata.mode() & 0o111 != 0
        } else {
            mode == Some("100755")
        };
        Classified::Hash(HashCandidate {
            name,
            mode: if executable { "100755" } else { "100644" },
            signature,
        })
    }

    async fn classify_submodule(&self, absolute: &Path, entry: &StatusEntry) -> EntryContent {
        let incomplete = |reason| EntryContent::Incomplete { reason };
        let flags = entry.submodule.as_deref().unwrap_or("S...").as_bytes();
        if flags.get(2) == Some(&b'M') || flags.get(3) == Some(&b'U') {
            return incomplete(IncompleteReason::DirtySubmodule);
        }
        // A submodule folder that was never populated has no `.git`, so git looking from it
        // finds the project around it. An empty prefix proves the folder is the top of a
        // repository of its own.
        let (code, prefix) = self
            .read(absolute, &["rev-parse", "--show-prefix"], None)
            .await;
        if code != 0 || !text(&prefix).is_empty() {
            return incomplete(IncompleteReason::Unreadable);
        }
        let (code, commit) = self
            .read(
                absolute,
                &["rev-parse", "-q", "--verify", "HEAD^{commit}"],
                None,
            )
            .await;
        if code != 0 {
            return incomplete(IncompleteReason::Unreadable);
        }
        EntryContent::Gitlink {
            mode: "160000".to_owned(),
            commit: text(&commit),
        }
    }

    async fn classify_symlink(
        &self,
        top: &Path,
        absolute: &Path,
        format: ObjectFormat,
        signature: Signature,
    ) -> EntryContent {
        let incomplete = |reason| EntryContent::Incomplete { reason };
        let Ok(target) = std::fs::read_link(absolute) else {
            return incomplete(IncompleteReason::Unreadable);
        };
        let unchanged = std::fs::symlink_metadata(absolute)
            .is_ok_and(|metadata| signature_of(&metadata) == signature);
        if !unchanged {
            return incomplete(IncompleteReason::ChangedWhileObserving);
        }
        match self
            .blob_id(top, format, target.as_os_str().as_bytes())
            .await
        {
            Some(blob) => EntryContent::Symlink {
                mode: "120000".to_owned(),
                blob,
            },
            None => incomplete(IncompleteReason::Unreadable),
        }
    }

    /// Git's object id for bytes stored as a blob, without touching the object store. A
    /// SHA-256 repository is hashed here; for SHA-1, which this crate has no implementation
    /// of, `git hash-object` is asked (never with `-w`).
    async fn blob_id(&self, top: &Path, format: ObjectFormat, bytes: &[u8]) -> Option<String> {
        match format {
            ObjectFormat::Sha256 => {
                let mut hash = Sha256::new();
                hash.update(format!("blob {}\0", bytes.len()).as_bytes());
                hash.update(bytes);
                Some(hex(&hash.finalize()))
            }
            ObjectFormat::Sha1 => {
                let (code, stdout) = self
                    .read(
                        top,
                        &["hash-object", "-t", "blob", "--no-filters", "--stdin"],
                        Some(bytes.to_vec()),
                    )
                    .await;
                (code == 0)
                    .then(|| text(&stdout))
                    .filter(|id| !id.is_empty())
            }
        }
    }

    /// Content ids for regular files, each confirmed unchanged since it was first looked at.
    async fn hash_files(&self, top: &Path, to_hash: Vec<HashCandidate>) -> Vec<ManifestEntry> {
        let names: Vec<&str> = to_hash
            .iter()
            .map(|candidate| candidate.name.as_str())
            .collect();
        let ids = self.hash_object_ids(top, &names).await;
        to_hash
            .iter()
            .enumerate()
            .map(|(index, candidate)| {
                let content = match ids.get(index).cloned().flatten() {
                    None => EntryContent::Incomplete {
                        reason: IncompleteReason::Unreadable,
                    },
                    Some(blob) => {
                        let unchanged = std::fs::symlink_metadata(top.join(&candidate.name))
                            .is_ok_and(|metadata| signature_of(&metadata) == candidate.signature);
                        if unchanged {
                            EntryContent::File {
                                mode: candidate.mode.to_owned(),
                                blob,
                            }
                        } else {
                            EntryContent::Incomplete {
                                reason: IncompleteReason::ChangedWhileObserving,
                            }
                        }
                    }
                };
                ManifestEntry {
                    path: CheckoutPath::Text(candidate.name.clone()),
                    content,
                }
            })
            .collect()
    }

    /// `hash-object` applies each path's clean filter and line-ending conversion, so the id
    /// equals the blob git would commit for these bytes. Git prints ids in input order and
    /// stops at the first path it cannot read, so that path is the one after the printed
    /// ids: it gets no id and the rest are hashed again. Output that cannot be matched to
    /// paths identifies none of them.
    async fn hash_object_ids(&self, top: &Path, names: &[&str]) -> Vec<Option<String>> {
        let mut ids: Vec<Option<String>> = Vec::new();
        while ids.len() < names.len() {
            let pending = &names[ids.len()..];
            let input: String = pending.iter().map(|name| stdin_path(name)).collect();
            let (code, stdout) = self
                .read(
                    top,
                    &["hash-object", "--stdin-paths"],
                    Some(input.into_bytes()),
                )
                .await;
            let printed: Vec<String> = String::from_utf8_lossy(&stdout)
                .lines()
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect();
            if code == 0 && printed.len() == pending.len() {
                ids.extend(printed.into_iter().map(Some));
            } else if code > 0 && printed.len() < pending.len() {
                ids.extend(printed.into_iter().map(Some));
                ids.push(None);
            } else {
                break;
            }
        }
        ids
    }

    /// A checkout that changed while it was read cannot be described as one instant: every
    /// path whose status record changed since `before` becomes `changed_while_observing`.
    /// `false` when the second status cannot be read.
    async fn mark_changed_while_observing(
        &self,
        top: &Path,
        before: &[u8],
        entries: &mut Vec<ManifestEntry>,
    ) -> bool {
        let (code, after) = self.read(top, &STATUS_ARGS, None).await;
        if code != 0 {
            return false;
        }
        if after == before {
            return true;
        }
        let Some(mut changed) = changed_paths(before, &after) else {
            return false;
        };
        let moved = EntryContent::Incomplete {
            reason: IncompleteReason::ChangedWhileObserving,
        };
        for entry in entries.iter_mut() {
            if changed.remove(&entry.path.bytes()) {
                entry.content = moved.clone();
            }
        }
        let mut rest: Vec<Vec<u8>> = changed.into_iter().collect();
        rest.sort();
        entries.extend(rest.into_iter().map(|raw| ManifestEntry {
            path: encode_path(&raw),
            content: moved.clone(),
        }));
        true
    }

    /// A fingerprint of every move `HEAD` has made in the checkout: the reflog of `HEAD` and
    /// of the branch it is on (`readCheckoutMark`). Two equal marks mean nothing moved `HEAD`
    /// between them, which two equal commits cannot show. `None` when the moves cannot be
    /// seen; a caller treats that as "may have moved".
    pub(crate) async fn checkout_mark(&self, cwd: &Path) -> Option<String> {
        if !has_git_marker(cwd) {
            return None;
        }
        let format = "--format=%H %gs";
        let (code, head) = self
            .read(cwd, &["reflog", "show", format, "HEAD", "--"], None)
            .await;
        if code != 0 || head.is_empty() {
            return None;
        }
        let (code, symbolic) = self.read(cwd, &["symbolic-ref", "-q", "HEAD"], None).await;
        // Exit 1 is a detached `HEAD`, which has no branch; anything else is a failed read.
        let reference = match code {
            0 => text(&symbolic),
            1 => String::new(),
            _ => return None,
        };
        let branch = if reference.is_empty() {
            Vec::new()
        } else {
            let (code, log) = self
                .read(cwd, &["reflog", "show", format, &reference, "--"], None)
                .await;
            // An empty log is no evidence: another worktree can move an unlogged branch,
            // and with it this checkout, without writing this checkout's `HEAD` log.
            if code != 0 || log.is_empty() {
                return None;
            }
            log
        };
        let mut hash = Sha256::new();
        hash.update(&head);
        hash.update(format!("\0{reference}\0").as_bytes());
        hash.update(&branch);
        Some(hex(&hash.finalize()))
    }
}

fn failed(sampled_at: &str) -> CheckoutSample {
    CheckoutSample::Unavailable {
        sampled_at: sampled_at.to_owned(),
        reason: UnavailableReason::GitFailed,
    }
}

/// The current instant as JavaScript's `toISOString()` writes it, which is what the
/// reference stores: UTC, to the millisecond.
fn now() -> String {
    let at = OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.millisecond()
    )
}

/// Whether a `.git` entry sits in `cwd` or in a folder above it: a folder without one is not
/// a git checkout (`hasGitMarker`).
fn has_git_marker(cwd: &Path) -> bool {
    let start = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    start
        .ancestors()
        .any(|dir| std::fs::symlink_metadata(dir.join(".git")).is_ok())
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

fn object_format(name: &str) -> Option<ObjectFormat> {
    match name {
        "sha1" => Some(ObjectFormat::Sha1),
        "sha256" => Some(ObjectFormat::Sha256),
        _ => None,
    }
}

/// Split `rev-parse` output that answers `--show-toplevel` first and then `count` one-word
/// answers. The top folder is the only answer that can itself hold a newline.
fn split_top_level(stdout: &[u8], count: usize) -> Option<(PathBuf, Vec<String>)> {
    let all = String::from_utf8_lossy(stdout);
    let all = all.strip_suffix('\n').unwrap_or(&all);
    let lines: Vec<&str> = all.split('\n').collect();
    if lines.len() <= count {
        return None;
    }
    let (top, rest) = lines.split_at(lines.len() - count);
    Some((
        PathBuf::from(top.join("\n")),
        rest.iter().map(|line| (*line).to_owned()).collect(),
    ))
}

/// Parse `git status --porcelain=v2 -z --branch --no-renames`. Records end with NUL and the
/// path is the last field, so a path with spaces or newlines stays one record. Header
/// records start with `#` and name no path. `None` for output of another shape.
fn parse_status(output: &[u8]) -> Option<Status> {
    const BRANCH_OID: &[u8] = b"# branch.oid ";
    let mut entries = Vec::new();
    let mut commit = None;
    for record in output
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        if record[0] != b'#' {
            entries.push(parse_status_entry(record)?);
        } else if let Some(oid) = record.strip_prefix(BRANCH_OID) {
            let oid = String::from_utf8_lossy(oid).into_owned();
            commit = Some((oid != "(initial)").then_some(oid));
        }
    }
    Some(Status { commit, entries })
}

fn parse_status_entry(record: &[u8]) -> Option<StatusEntry> {
    // Fields separated by spaces precede the path, counting the record type: 8 for an
    // ordinary record (`1 XY sub mH mI mW hH hI`), 10 for an unmerged one
    // (`u XY sub m1 m2 m3 mW h1 h2 h3`).
    let (field_count, mode_field) = match record[0] {
        b'?' => {
            return Some(StatusEntry {
                raw: record.get(2..)?.to_vec(),
                worktree_mode: None,
                submodule: None,
                staged: false,
                unstaged: false,
                untracked: true,
            });
        }
        b'1' => (8, 5),
        b'u' => (10, 6),
        _ => return None,
    };
    let mut fields = Vec::with_capacity(field_count);
    let mut rest = record;
    for _ in 0..field_count {
        let space = rest.iter().position(|byte| *byte == b' ')?;
        fields.push(String::from_utf8_lossy(&rest[..space]).into_owned());
        rest = &rest[space + 1..];
    }
    let xy = fields[1].as_bytes();
    Some(StatusEntry {
        raw: rest.to_vec(),
        worktree_mode: Some(fields[mode_field].clone()),
        submodule: Some(fields[2].clone()),
        staged: xy.first() != Some(&b'.'),
        unstaged: xy.get(1) != Some(&b'.'),
        untracked: false,
    })
}

/// One entry per path. `git rm --cached` gives two records for one file: a tracked record
/// whose working-tree mode is 000000 (the index no longer tracks it) and an untracked one
/// (it is still on disk). The file exists, so the untracked record describes it; otherwise
/// the tracked record's mode is the authority.
fn one_per_path(status_entries: &[StatusEntry]) -> Vec<&StatusEntry> {
    let authority = |entry: &StatusEntry| {
        if entry.untracked {
            1
        } else if entry.worktree_mode.as_deref() == Some("000000") {
            0
        } else {
            2
        }
    };
    let mut order: Vec<&StatusEntry> = Vec::new();
    let mut by_path: HashMap<&[u8], usize> = HashMap::new();
    for entry in status_entries {
        match by_path.get(entry.raw.as_slice()) {
            Some(&at) => {
                if authority(entry) > authority(order[at]) {
                    order[at] = entry;
                }
            }
            None => {
                by_path.insert(entry.raw.as_slice(), order.len());
                order.push(entry);
            }
        }
    }
    order
}

/// The paths of the records found in only one of two status outputs.
fn changed_paths(before: &[u8], after: &[u8]) -> Option<HashSet<Vec<u8>>> {
    let records = |output: &'_ [u8]| -> HashSet<Vec<u8>> {
        output
            .split(|byte| *byte == 0)
            .filter(|record| !record.is_empty())
            .map(<[u8]>::to_vec)
            .collect()
    };
    let (before, after) = (records(before), records(after));
    let mut moved = Vec::new();
    for record in before.symmetric_difference(&after) {
        moved.extend_from_slice(record);
        moved.push(0);
    }
    Some(
        parse_status(&moved)?
            .entries
            .into_iter()
            .map(|entry| entry.raw)
            .collect(),
    )
}

fn signature_of(metadata: &std::fs::Metadata) -> Signature {
    Signature {
        ino: metadata.ino(),
        size: metadata.size(),
        mtime: (metadata.mtime(), metadata.mtime_nsec()),
        mode: metadata.mode(),
    }
}

/// UTF-8 text when the bytes are UTF-8, base64 otherwise.
fn encode_path(raw: &[u8]) -> CheckoutPath {
    match std::str::from_utf8(raw) {
        Ok(text) => CheckoutPath::Text(text.to_owned()),
        Err(_) => CheckoutPath::Bytes {
            base64: base64(raw),
        },
    }
}

impl CheckoutPath {
    /// The path's raw bytes: what orders and identifies the entries of a manifest.
    fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Text(text) => text.as_bytes().to_vec(),
            Self::Bytes { base64 } => unbase64(base64),
        }
    }
}

/// Quote a path for `hash-object --stdin-paths`, which unquotes every line that starts with
/// `"`. Quoting every path keeps a name that starts with `"` or holds a newline from being
/// read as another file.
fn stdin_path(path: &str) -> String {
    let mut quoted = String::with_capacity(path.len() + 3);
    quoted.push('"');
    for c in path.chars() {
        match c {
            '\n' => quoted.push_str("\\n"),
            '\\' | '"' => {
                quoted.push('\\');
                quoted.push(c);
            }
            other => quoted.push(other),
        }
    }
    quoted.push_str("\"\n");
    quoted
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let bits = (u32::from(group[0]) << 16) | (u32::from(group[1]) << 8) | u32::from(group[2]);
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(BASE64[((bits >> (18 - 6 * index)) & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The bytes a base64 text of this module stands for.
fn unbase64(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut bits = 0u32;
    let mut count = 0;
    for byte in text.bytes() {
        let Some(value) = BASE64.iter().position(|digit| *digit == byte) else {
            continue;
        };
        bits = (bits << 6) | value as u32;
        count += 1;
        if count == 4 {
            out.extend_from_slice(&[(bits >> 16) as u8, (bits >> 8) as u8, bits as u8]);
            bits = 0;
            count = 0;
        }
    }
    match count {
        2 => out.push((bits >> 4) as u8),
        3 => out.extend_from_slice(&[(bits >> 10) as u8, (bits >> 2) as u8]),
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(commit: &str) -> CheckoutSample {
        CheckoutSample::Git {
            sampled_at: "2026-12-14T09:52:32.605Z".to_owned(),
            commit: Some(commit.to_owned()),
            tree: Some("t".repeat(40)),
            worktree: SampledWorktree::Clean,
        }
    }

    fn observed(commit: &str, mark: Option<&str>) -> Observed {
        Observed {
            sample: clean(commit),
            mark: mark.map(str::to_owned),
        }
    }

    fn held(commit: &str) -> ResultCommit {
        ResultCommit::Held {
            commit: commit.to_owned(),
        }
    }

    fn not_held(reason: NotHeldReason) -> ResultCommit {
        ResultCommit::NotHeld { reason }
    }

    /// The shape of the baselines the reference installation stored
    /// (`remote_agent_workflow_runs.checkout_baseline`).
    #[test]
    fn a_clean_baseline_is_stored_as_the_reference_stores_it() {
        let commit = "a".repeat(40);
        let observation = record_sample(
            clean(&commit),
            "run-1",
            Path::new("/nonexistent"),
            Some(&commit),
        )
        .expect("a clean sample writes nothing");
        assert_eq!(
            serde_json::to_string(&observation).expect("json"),
            format!(
                r#"{{"kind":"git","sampledAt":"2026-12-14T09:52:32.605Z","commit":"{commit}","tree":"{}","cutFromCommit":"{commit}","worktree":{{"status":"clean"}}}}"#,
                "t".repeat(40)
            )
        );
        let reused =
            record_sample(clean(&commit), "run-1", Path::new("/nonexistent"), None).expect("clean");
        let json = serde_json::to_string(&reused).expect("json");
        assert!(!json.contains("cutFromCommit"), "{json}");
        let back: CheckoutObservation = serde_json::from_str(&json).expect("an observation");
        assert_eq!(back, reused);
    }

    #[test]
    fn other_observations_keep_the_reference_shape() {
        let not_git = CheckoutObservation::NotGit {
            sampled_at: "2026-12-14T09:52:32.605Z".to_owned(),
        };
        assert_eq!(
            serde_json::to_string(&not_git).expect("json"),
            r#"{"kind":"not_git","sampledAt":"2026-12-14T09:52:32.605Z"}"#
        );
        let unavailable = CheckoutObservation::Unavailable {
            sampled_at: "2026-12-14T09:52:32.605Z".to_owned(),
            reason: UnavailableReason::GitFailed,
        };
        assert_eq!(
            serde_json::to_string(&unavailable).expect("json"),
            r#"{"kind":"unavailable","sampledAt":"2026-12-14T09:52:32.605Z","reason":"git_failed"}"#
        );
        let entry = ManifestEntry {
            path: CheckoutPath::Text("src/a.rs".to_owned()),
            content: EntryContent::File {
                mode: "100644".to_owned(),
                blob: "b".repeat(40),
            },
        };
        assert_eq!(
            serde_json::to_string(&entry).expect("json"),
            format!(
                r#"{{"path":"src/a.rs","kind":"file","mode":"100644","blob":"{}"}}"#,
                "b".repeat(40)
            )
        );
        let absent = ManifestEntry {
            path: CheckoutPath::Bytes {
                base64: base64(b"caf\xe9"),
            },
            content: EntryContent::Absent,
        };
        assert_eq!(
            serde_json::to_string(&absent).expect("json"),
            r#"{"path":{"base64":"Y2Fm6Q=="},"kind":"absent"}"#
        );
    }

    #[test]
    fn a_result_commit_is_stored_as_the_reference_stores_it() {
        assert_eq!(
            serde_json::to_string(&held("abc")).expect("json"),
            r#"{"held":true,"commit":"abc"}"#
        );
        assert_eq!(
            serde_json::to_string(&not_held(NotHeldReason::NotGit)).expect("json"),
            r#"{"held":false,"reason":"not_git"}"#
        );
        let back: ResultCommit =
            serde_json::from_str(r#"{"held":false,"reason":"moved"}"#).expect("a result");
        assert_eq!(back, not_held(NotHeldReason::Moved));
        assert!(serde_json::from_str::<ResultCommit>(r#"{"held":true}"#).is_err());
    }

    #[test]
    fn a_result_holds_only_at_a_clean_commit_nothing_moved_from() {
        let at = ReturnsObservation::Observed(observed("c1", Some("m1")));
        assert_eq!(
            held_through_completion(Some(&at), &observed("c1", Some("m1"))),
            held("c1")
        );
        assert_eq!(
            held_through_completion(Some(&at), &observed("c2", Some("m2"))),
            not_held(NotHeldReason::Moved)
        );
        // Moved away and back: the commits read equal, the marks do not.
        assert_eq!(
            held_through_completion(Some(&at), &observed("c1", Some("m3"))),
            not_held(NotHeldReason::Moved)
        );
        assert_eq!(
            held_through_completion(Some(&at), &observed("c1", None)),
            not_held(NotHeldReason::Unobserved)
        );
        assert_eq!(
            held_through_completion(None, &observed("c1", Some("m1"))),
            not_held(NotHeldReason::Unobserved)
        );
        assert_eq!(
            held_through_completion(
                Some(&ReturnsObservation::Concurrent),
                &observed("c1", Some("m1"))
            ),
            not_held(NotHeldReason::Concurrent)
        );
        let dirty_end = Observed {
            sample: CheckoutSample::Git {
                sampled_at: String::new(),
                commit: Some("c1".to_owned()),
                tree: None,
                worktree: SampledWorktree::Dirty {
                    staged: 0,
                    unstaged: 1,
                    untracked: 0,
                    manifest: CheckoutManifest {
                        version: 1,
                        object_format: ObjectFormat::Sha1,
                        commit: Some("c1".to_owned()),
                        entries: Vec::new(),
                    },
                },
            },
            mark: Some("m1".to_owned()),
        };
        assert_eq!(
            held_through_completion(Some(&at), &dirty_end),
            not_held(NotHeldReason::Dirty)
        );
        assert_eq!(end_commit(&dirty_end.sample), None);
        assert_eq!(end_commit(&clean("c9")), Some("c9".to_owned()));
    }

    #[test]
    fn a_run_without_the_path_lock_must_not_have_seen_head_move() {
        let baseline =
            record_sample(clean("c1"), "run", Path::new("/nonexistent"), None).expect("clean");
        assert_eq!(
            held_since_start(held("c1"), Some(&baseline), Some("m"), Some("m")),
            held("c1")
        );
        assert_eq!(
            held_since_start(held("c1"), Some(&baseline), Some("m"), Some("n")),
            not_held(NotHeldReason::Moved)
        );
        assert_eq!(
            held_since_start(held("c2"), Some(&baseline), Some("m"), Some("m")),
            not_held(NotHeldReason::Moved)
        );
        assert_eq!(
            held_since_start(held("c1"), Some(&baseline), None, Some("m")),
            not_held(NotHeldReason::Unobserved)
        );
        assert_eq!(
            held_since_start(held("c1"), None, Some("m"), Some("m")),
            not_held(NotHeldReason::Unobserved)
        );
        assert_eq!(
            held_since_start(
                not_held(NotHeldReason::Dirty),
                Some(&baseline),
                Some("m"),
                Some("m")
            ),
            not_held(NotHeldReason::Dirty)
        );
    }

    #[test]
    fn status_records_are_read_by_fields() {
        let output = b"# branch.oid 1234\0# branch.head main\0\
1 .M N... 100644 100644 100644 aaaa bbbb src/with space.rs\0\
1 D. N... 100644 000000 000000 aaaa 0000 gone.txt\0\
1 A. N... 000000 100755 100755 0000 cccc run.sh\0\
u UU N... 100644 100644 100644 100644 a b c both.txt\0\
? new file.txt\0";
        let status = parse_status(output).expect("a status");
        assert_eq!(status.commit, Some(Some("1234".to_owned())));
        let paths: Vec<&[u8]> = status
            .entries
            .iter()
            .map(|entry| entry.raw.as_slice())
            .collect();
        assert_eq!(
            paths,
            [
                &b"src/with space.rs"[..],
                b"gone.txt",
                b"run.sh",
                b"both.txt",
                b"new file.txt"
            ]
        );
        let modified = &status.entries[0];
        assert!(!modified.staged && modified.unstaged && !modified.untracked);
        assert_eq!(modified.worktree_mode.as_deref(), Some("100644"));
        let deleted = &status.entries[1];
        assert!(deleted.staged && !deleted.unstaged);
        assert_eq!(deleted.worktree_mode.as_deref(), Some("000000"));
        assert_eq!(status.entries[2].worktree_mode.as_deref(), Some("100755"));
        assert_eq!(status.entries[3].worktree_mode.as_deref(), Some("100644"));
        assert!(status.entries[4].untracked);

        let unborn =
            parse_status(b"# branch.oid (initial)\0# branch.head main\0").expect("a status");
        assert_eq!(unborn.commit, Some(None));
        assert!(unborn.entries.is_empty());
        assert_eq!(
            parse_status(b"# branch.head main\0")
                .expect("a status")
                .commit,
            None
        );
        assert_eq!(parse_status(b"2 R. N... 1 2 3 a b R100 new\0old\0"), None);
        assert_eq!(parse_status(b"1 .M truncated\0"), None);
    }

    #[test]
    fn a_file_untracked_after_rm_cached_is_described_once() {
        let output = b"# branch.oid 1\x001 D. N... 100644 000000 000000 a 0 kept.txt\0? kept.txt\0";
        let status = parse_status(output).expect("a status");
        let one = one_per_path(&status.entries);
        assert_eq!(one.len(), 1);
        assert!(one[0].untracked);
    }

    #[test]
    fn changed_records_name_their_paths() {
        let before = b"# branch.oid 1\x001 .M N... 100644 100644 100644 a b one.txt\0? two.txt\0";
        let after = b"# branch.oid 1\x001 .M N... 100644 100644 100644 a b one.txt\0? three.txt\0";
        let changed = changed_paths(before, after).expect("paths");
        let mut names: Vec<_> = changed.into_iter().collect();
        names.sort();
        assert_eq!(names, [b"three.txt".to_vec(), b"two.txt".to_vec()]);
    }

    #[test]
    fn paths_are_quoted_for_hash_object() {
        assert_eq!(stdin_path("plain.txt"), "\"plain.txt\"\n");
        assert_eq!(stdin_path("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"\n");
    }

    #[test]
    fn base64_round_trips() {
        for (bytes, encoded) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"\xff\xfe\xfd", "//79"),
        ] {
            assert_eq!(base64(bytes), encoded);
            assert_eq!(unbase64(encoded), bytes);
        }
    }

    #[test]
    fn the_top_folder_may_hold_a_newline() {
        let (top, rest) = split_top_level(b"/srv/odd\nname\nsha1\nabc\n", 2).expect("a head");
        assert_eq!(top, PathBuf::from("/srv/odd\nname"));
        assert_eq!(rest, ["sha1", "abc"]);
        assert_eq!(split_top_level(b"sha1\n", 1), None);
    }

    #[test]
    fn instants_are_written_to_the_millisecond() {
        let at = now();
        assert_eq!(at.len(), "2026-12-14T09:52:32.605Z".len(), "{at}");
        assert!(
            at.ends_with('Z') && at.as_bytes()[10] == b'T' && at.as_bytes()[19] == b'.',
            "{at}"
        );
    }
}
