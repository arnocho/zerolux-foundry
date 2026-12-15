use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::checkouts::SharedWorktrees;
use crate::git::READ;
use crate::layout::{absolute_lexical, resolved};
use crate::naming::hex;

/// How many changed paths a violation names.
const NAMED_PATHS: usize = 10;

/// What differed from the commit in a working tree at one instant: each path `git status`
/// lists, with its status letters and a fingerprint of what is on disk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snapshot {
    entries: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    /// The two status letters of `git status --porcelain=v1`.
    status: String,
    content: Content,
}

/// What is at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Content {
    /// A regular file, by the sha256 of its bytes.
    File(String),
    /// A symbolic link, by its target.
    Symlink(Vec<u8>),
    /// Nothing: a deleted file.
    Missing,
    /// Anything else, by its mode.
    Other(u32),
}

impl Snapshot {
    /// Whether the working tree equalled its commit, engine folders aside.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// How many paths differed from the commit.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The paths that differed from the commit, relative to the top of the working tree.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }
}

/// The paths that are not the same in two snapshots: listed in only one, or with another
/// status or other content. Sorted as the reference sorts them.
pub fn changed_paths(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let mut changed: Vec<String> = before
        .entries
        .keys()
        .chain(after.entries.keys())
        .filter(|path| before.entries.get(*path) != after.entries.get(*path))
        .cloned()
        .collect();
    // JavaScript's default sort, which orders by UTF-16 code units.
    changed.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    changed.dedup();
    changed
}

/// The error of a node that declared `mutates_checkout: false` and whose working tree
/// changed, in the reference's words; `None` when nothing changed. `guarded_siblings` are
/// the other guarded nodes that ran beside it in the same layer: with any, the change may
/// not be this node's alone, and the message says so.
pub fn guard_violation(
    node_id: &str,
    changed: &[String],
    guarded_siblings: &[&str],
) -> Option<String> {
    if changed.is_empty() {
        return None;
    }
    let paths = changed
        .iter()
        .take(NAMED_PATHS)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let siblings: Vec<String> = guarded_siblings
        .iter()
        .filter(|id| **id != node_id)
        .map(|id| format!("`{id}`"))
        .collect();
    Some(if siblings.is_empty() {
        format!(
            "Node `{node_id}` declared `mutates_checkout: false` but modified the working tree: {paths}"
        )
    } else {
        format!(
            "Node `{node_id}` declared `mutates_checkout: false`, and the working tree changed; the guarded siblings {} also ran in this parallel layer, so the change may not be this node's alone: {paths}",
            siblings.join(", ")
        )
    })
}

impl SharedWorktrees {
    /// Snapshot the working tree `cwd` is in, leaving out what lies in an `exclude` folder.
    /// `None` when git or the file system cannot be read: a partial observation cannot
    /// show that the checkout stayed unchanged, so the engine skips the check instead.
    pub(crate) async fn snapshot_checkout(
        &self,
        cwd: &Path,
        exclude: &[PathBuf],
    ) -> Option<Snapshot> {
        let status = self
            .git
            .cmd(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
            .dir(cwd)
            .timeout(READ)
            .run()
            .await;
        let status = match status {
            Ok(output) if output.ok() => output.stdout,
            Ok(output) => return unavailable(cwd, &output.stderr),
            Err(error) => return unavailable(cwd, &error.to_string()),
        };
        if status.is_empty() {
            return Some(Snapshot::default());
        }
        // Status paths are relative to the top of the working tree. The top is spelled from
        // `cwd` as the caller wrote it: git's own absolute path resolves links, and the
        // excluded folders are compared in the caller's spelling.
        let cdup = match self
            .git
            .cmd(["rev-parse", "--show-cdup"])
            .dir(cwd)
            .ok()
            .await
        {
            Ok(output) => output.stdout,
            Err(error) => return unavailable(cwd, &error.to_string()),
        };
        let cdup = cdup.strip_suffix(b"\n").unwrap_or(&cdup);
        let cdup = cdup.strip_suffix(b"\r").unwrap_or(cdup);
        let top = absolute_lexical(&cwd.join(OsStr::from_bytes(cdup)));
        let exclude = Excluded::new(exclude);

        let mut listed: Vec<(String, String, PathBuf)> = Vec::new();
        let mut seen = HashSet::new();
        let mut records = status.split(|byte| *byte == 0);
        while let Some(record) = records.next() {
            if record.len() < 4 {
                continue;
            }
            let letters = String::from_utf8_lossy(&record[..2]).into_owned();
            let mut paths = vec![&record[3..]];
            // A rename or a copy gives the destination first and its source next.
            if letters.contains(['R', 'C'])
                && let Some(source) = records.next()
            {
                paths.push(source);
            }
            for raw in paths {
                let absolute = absolute_lexical(&top.join(OsStr::from_bytes(raw)));
                let name = String::from_utf8_lossy(raw).into_owned();
                // A path is described once, by the first record that names it.
                if exclude.holds(&absolute) || !seen.insert(name.clone()) {
                    continue;
                }
                listed.push((name, letters.clone(), absolute));
            }
        }

        // Hashing reads whole files: off the async threads.
        let fingerprinted = tokio::task::spawn_blocking(move || {
            listed
                .into_iter()
                .map(|(name, status, absolute)| {
                    fingerprint(&absolute).map(|content| (name, Entry { status, content }))
                })
                .collect::<std::io::Result<BTreeMap<String, Entry>>>()
        })
        .await;
        match fingerprinted {
            Ok(Ok(entries)) => Some(Snapshot { entries }),
            Ok(Err(error)) => unavailable(cwd, &error.to_string()),
            Err(error) => unavailable(cwd, &error.to_string()),
        }
    }
}

fn unavailable(cwd: &Path, why: &str) -> Option<Snapshot> {
    tracing::warn!(cwd = %cwd.display(), why, "checkout snapshot unavailable");
    None
}

/// The folders whose content never counts, in the caller's spelling and with links
/// resolved, so a folder reached through a link is recognised either way.
struct Excluded {
    lexical: Vec<PathBuf>,
    real: Vec<PathBuf>,
}

impl Excluded {
    fn new(dirs: &[PathBuf]) -> Self {
        Self {
            lexical: dirs.iter().map(|dir| absolute_lexical(dir)).collect(),
            real: dirs.iter().map(|dir| resolved(dir)).collect(),
        }
    }

    /// Whether `path` is one of the folders or lies in one.
    fn holds(&self, path: &Path) -> bool {
        if self.lexical.iter().any(|dir| path.starts_with(dir)) {
            return true;
        }
        if self.real.is_empty() {
            return false;
        }
        // The parent is resolved, not the path: a link that is itself the changed path
        // must not be followed to wherever it points.
        let real = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => resolved(parent).join(name),
            _ => resolved(path),
        };
        self.real.iter().any(|dir| real.starts_with(dir))
    }
}

/// What is at `path`, without following a link.
fn fingerprint(path: &Path) -> std::io::Result<Content> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Content::Missing),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() {
        return Ok(Content::Symlink(
            std::fs::read_link(path)?.as_os_str().as_bytes().to_vec(),
        ));
    }
    if !metadata.is_file() {
        return Ok(Content::Other(metadata.mode()));
    }
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(Content::File(hex(&hash.finalize())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(entries: &[(&str, &str, Content)]) -> Snapshot {
        Snapshot {
            entries: entries
                .iter()
                .map(|(path, status, content)| {
                    (
                        (*path).to_owned(),
                        Entry {
                            status: (*status).to_owned(),
                            content: content.clone(),
                        },
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn a_path_changes_when_it_appears_goes_or_differs() {
        let file = |hash: &str| Content::File(hash.to_owned());
        let before = snapshot(&[
            ("kept.txt", " M", file("1")),
            ("dirtier.txt", " M", file("2")),
            ("staged.txt", " M", file("3")),
            ("restored.txt", " M", file("4")),
            ("gone.txt", "??", file("5")),
        ]);
        let after = snapshot(&[
            ("kept.txt", " M", file("1")),
            ("dirtier.txt", " M", file("9")),
            ("staged.txt", "M ", file("3")),
            ("gone.txt", " D", Content::Missing),
            ("new.txt", "??", file("6")),
        ]);
        assert_eq!(
            changed_paths(&before, &after),
            [
                "dirtier.txt",
                "gone.txt",
                "new.txt",
                "restored.txt",
                "staged.txt"
            ]
        );
        assert!(changed_paths(&before, &before).is_empty());
        assert_eq!(before.len(), 5);
        assert!(Snapshot::default().is_empty());
    }

    #[test]
    fn a_violation_names_the_node_and_at_most_ten_paths() {
        assert_eq!(guard_violation("review", &[], &[]), None);
        let changed: Vec<String> = (0..12).map(|n| format!("f{n:02}.txt")).collect();
        let message = guard_violation("review", &changed, &["review"]).expect("a violation");
        assert_eq!(
            message,
            "Node `review` declared `mutates_checkout: false` but modified the working tree: f00.txt, f01.txt, f02.txt, f03.txt, f04.txt, f05.txt, f06.txt, f07.txt, f08.txt, f09.txt"
        );
        let shared = guard_violation("review", &changed[..1], &["lint", "review", "types"])
            .expect("a violation");
        assert_eq!(
            shared,
            "Node `review` declared `mutates_checkout: false`, and the working tree changed; the guarded siblings `lint`, `types` also ran in this parallel layer, so the change may not be this node's alone: f00.txt"
        );
    }
}
