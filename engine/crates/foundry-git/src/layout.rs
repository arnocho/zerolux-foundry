use std::path::{Component, Path, PathBuf};

use crate::project::Project;

/// The owner a project without an `owner/repository` name is filed under.
const LOCAL_OWNER: &str = "_local";

/// The folder that holds every project's clone and worktrees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    workspaces: PathBuf,
}

impl Layout {
    /// A layout rooted at `workspaces`.
    pub fn new(workspaces: impl Into<PathBuf>) -> Self {
        Self {
            workspaces: workspaces.into(),
        }
    }

    /// The root folder.
    pub fn workspaces(&self) -> &Path {
        &self.workspaces
    }

    /// The folder of the project filed under `owner` and `repository`.
    pub fn project_root(&self, owner: &str, repository: &str) -> PathBuf {
        self.workspaces.join(owner).join(repository)
    }

    /// Where the clone of `owner/repository` goes.
    pub fn source(&self, owner: &str, repository: &str) -> PathBuf {
        self.project_root(owner, repository).join("source")
    }

    /// The folder that holds `project`'s worktrees.
    pub fn worktrees(&self, project: &Project) -> PathBuf {
        let (owner, repository) = project_identity(&project.name, &project.default_cwd);
        self.project_root(&owner, &repository).join("worktrees")
    }

    /// Where the worktree of `branch` goes: the branch name, verbatim, under the project's
    /// worktrees (`worktreePathFor` in
    /// the workflow contract). A branch with a `/`
    /// in its name gets nested folders.
    pub fn worktree(&self, project: &Project, branch: &str) -> PathBuf {
        self.worktrees(project).join(branch)
    }

    /// Whether `path` is inside the workspaces: a clone the engine made is the engine's to
    /// reset, a checkout registered in place is not (`isInsideLegacyWorkspaces`).
    pub fn manages(&self, path: &Path) -> bool {
        inside(&resolved(&self.workspaces), &resolved(path))
    }
}

/// `owner` and `repository` when `name` is exactly `owner/repository`, each made of letters,
/// digits, `.`, `_` and `-` and neither `.` nor `..` (`parseOwnerRepo` in the reference).
pub fn parse_owner_repo(name: &str) -> Option<(&str, &str)> {
    let (owner, repository) = name.split_once('/')?;
    (segment_ok(owner) && segment_ok(repository)).then_some((owner, repository))
}

fn segment_ok(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The folder a project is filed under: its `owner/repository` name, else `_local/<folder>`
/// (`resolveRepoProjectIdentity` in the reference).
pub(crate) fn project_identity(name: &str, checkout: &Path) -> (String, String) {
    if let Some((owner, repository)) = parse_owner_repo(name) {
        return (owner.to_owned(), repository.to_owned());
    }
    let folder = checkout
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| segment_ok(name))
        .unwrap_or_else(|| "repository".to_owned());
    (LOCAL_OWNER.to_owned(), folder)
}

/// `path` with its symlinks resolved as far as it exists, the rest kept as written. Git
/// reports real paths, and on some systems the temporary folder is itself a link.
pub(crate) fn resolved(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_os_string());
                existing = parent;
                if let Ok(real) = std::fs::canonicalize(existing) {
                    return missing
                        .iter()
                        .rev()
                        .fold(real, |path, name| path.join(name));
                }
            }
            _ => return lexical(path),
        }
    }
}

/// `path` without `.` and with `..` applied, read as text only.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// `path` made absolute against the current directory, with `.` and `..` applied as text.
/// No link is resolved, so the caller's spelling of the path is kept.
pub(crate) fn absolute_lexical(path: &Path) -> PathBuf {
    lexical(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

/// Whether `path` is `root` or below it.
pub(crate) fn inside(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
}

/// Whether two paths name the same place.
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    resolved(a) == resolved(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, cwd: &str) -> Project {
        Project {
            name: name.to_owned(),
            repository_url: None,
            default_cwd: PathBuf::from(cwd),
            default_branch: None,
        }
    }

    #[test]
    fn the_layout_is_the_references() {
        let layout = Layout::new("/foundry/workspaces");
        assert_eq!(
            layout.source("acme", "widgets"),
            PathBuf::from("/foundry/workspaces/acme/widgets/source")
        );
        let clone = project("acme/widgets", "/foundry/workspaces/acme/widgets/source");
        assert_eq!(
            layout.worktree(&clone, "foundry/task-software-order-541fbe72"),
            PathBuf::from(
                "/foundry/workspaces/acme/widgets/worktrees/foundry/task-software-order-541fbe72"
            )
        );
        let local = project("scratch", "/home/dev/scratch");
        assert_eq!(
            layout.worktrees(&local),
            PathBuf::from("/foundry/workspaces/_local/scratch/worktrees")
        );
    }

    #[test]
    fn owner_and_repository_are_two_plain_segments() {
        assert_eq!(parse_owner_repo("acme/widgets"), Some(("acme", "widgets")));
        assert_eq!(parse_owner_repo("a.b/c_d-e"), Some(("a.b", "c_d-e")));
        for name in [
            "widgets", "a/b/c", "../x", "a/..", "a/", "/b", "a b/c", "a/b c",
        ] {
            assert_eq!(parse_owner_repo(name), None, "{name}");
        }
    }

    #[test]
    fn only_paths_under_the_workspaces_are_managed() {
        let layout = Layout::new("/foundry/workspaces");
        assert!(layout.manages(Path::new("/foundry/workspaces/acme/widgets/source")));
        assert!(!layout.manages(Path::new("/foundry/workspaces-old/acme")));
        assert!(!layout.manages(Path::new("/home/dev/scratch")));
        assert!(!layout.manages(Path::new("/foundry/workspaces/../elsewhere")));
    }
}
