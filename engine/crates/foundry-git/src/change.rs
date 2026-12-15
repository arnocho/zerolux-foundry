use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::checkouts::SharedWorktrees;
use crate::git::READ;

/// The size of a change, with the reference's field names so the stored JSON is the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeSize {
    /// The commit the work was cut from.
    pub base: String,
    /// The commit the change is measured at.
    pub commit: String,
    /// Files changed. A rename is one file.
    pub files: u64,
    /// Lines added. A binary file adds none.
    pub added: u64,
    /// Lines removed.
    pub removed: u64,
}

impl SharedWorktrees {
    /// The change at `commit` against `base`, read in the checkout at `cwd`. `None`, never
    /// zeros, when it cannot be measured: a size of nothing would read as a run that
    /// changed nothing.
    pub(crate) async fn measure_change(
        &self,
        cwd: &Path,
        base: &str,
        commit: &str,
    ) -> Option<ChangeSize> {
        // Both ids come from stored records; one that is not an object id must not reach
        // `git` where it could read as an option.
        if !is_object_id(base) || !is_object_id(commit) {
            return None;
        }
        let output = self
            .git
            .cmd([
                "diff",
                "--numstat",
                "-z",
                "--find-renames",
                // Neither a diff driver nor a text conversion the repository configures
                // runs on the engine's behalf.
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=none",
                base,
                commit,
            ])
            .dir(cwd)
            .timeout(READ)
            .run()
            .await;
        let output = match output {
            Ok(output) if output.ok() => output,
            Ok(output) => {
                tracing::info!(code = output.code, "change size unavailable: diff failed");
                return None;
            }
            Err(error) => {
                tracing::warn!(%error, "change size unavailable");
                return None;
            }
        };
        let (files, added, removed) = sum_numstat(&output.stdout);
        Some(ChangeSize {
            base: base.to_owned(),
            commit: commit.to_owned(),
            files,
            added,
            removed,
        })
    }
}

/// A full object id: 40 hexadecimal characters, or 64 in a SHA-256 repository.
pub(crate) fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Sum `git diff --numstat -z --find-renames` output. A file is `<added>\t<removed>\t<path>`
/// ended by NUL; a rename leaves the path empty, and its old and new paths follow as two
/// more NUL-ended fields. A binary file reports `-` for both counts and adds no line.
fn sum_numstat(output: &[u8]) -> (u64, u64, u64) {
    let (mut files, mut added, mut removed) = (0u64, 0u64, 0u64);
    let mut fields = output.split(|byte| *byte == 0);
    while let Some(field) = fields.next() {
        if field.is_empty() {
            continue;
        }
        let mut parts = field.splitn(3, |byte| *byte == b'\t');
        let add = parts.next().unwrap_or_default();
        let remove = parts.next().unwrap_or_default();
        if parts.next().is_some_and(<[u8]>::is_empty) {
            // A rename: skip its two paths.
            fields.next();
            fields.next();
        }
        files += 1;
        added += count(add);
        removed += count(remove);
    }
    (files, added, removed)
}

fn count(field: &[u8]) -> u64 {
    std::str::from_utf8(field)
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numstat_counts_files_and_lines() {
        let output = b"3\t1\tsrc/a.rs\x000\t7\tgone.txt\x00-\t-\tlogo.png\x002\t0\t\0old name.rs\0new name.rs\x0010\t0\twith\ttab.txt\0";
        assert_eq!(sum_numstat(output), (5, 15, 8));
        assert_eq!(sum_numstat(b""), (0, 0, 0));
    }

    #[test]
    fn a_change_size_is_stored_as_the_reference_stores_it() {
        let size = ChangeSize {
            base: "a".repeat(40),
            commit: "b".repeat(40),
            files: 2,
            added: 10,
            removed: 3,
        };
        assert_eq!(
            serde_json::to_string(&size).expect("json"),
            format!(
                r#"{{"base":"{}","commit":"{}","files":2,"added":10,"removed":3}}"#,
                "a".repeat(40),
                "b".repeat(40)
            )
        );
    }

    #[test]
    fn only_full_object_ids_reach_git() {
        assert!(is_object_id(&"a".repeat(40)));
        assert!(is_object_id(&"0".repeat(64)));
        for text in [
            "",
            "HEAD",
            "--output=/tmp/x",
            &"g".repeat(40),
            &"a".repeat(39),
        ] {
            assert!(!is_object_id(text), "{text}");
        }
    }
}
