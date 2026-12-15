//! Real repositories in temporary folders for the tests: a bare repository stands for the
//! remote, reached through a `file://` URL. No network, no token.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use foundry_git::{Checkouts, Project, RegisterProject, SharedWorktrees};

/// A folder of its own under the system's temporary folder, removed when dropped.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foundry-git-it-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("a temporary folder");
        Self(std::fs::canonicalize(&path).expect("the folder just made"))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // A test may leave a read-only folder behind.
        let _ = Command::new("chmod")
            .arg("-R")
            .arg("u+rwx")
            .arg(&self.0)
            .output();
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run `git` for the test itself, as a developer would: hooks on, a fixed identity, and no
/// configuration of the machine the tests run on.
pub fn try_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=foundry-test",
            "-c",
            "user.email=foundry-test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "advice.detachedHead=false",
        ])
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .expect("git starts");
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// As [`try_git`], for a command that must succeed.
pub fn git(dir: &Path, args: &[&str]) -> String {
    match try_git(dir, args) {
        Ok(output) => output,
        Err(error) => panic!("git {args:?} in {} failed: {error}", dir.display()),
    }
}

/// Write a file, creating its folders.
pub fn write(path: &Path, content: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the parent folder");
    }
    std::fs::write(path, content).expect("the file is written");
}

/// Write `file` in the checkout at `dir` and commit it; returns the commit.
pub fn commit(dir: &Path, file: &str, content: &str, message: &str) -> String {
    write(&dir.join(file), content);
    git(dir, &["add", "--", file]);
    git(dir, &["commit", "--quiet", "-m", message]);
    head(dir)
}

/// The commit a checkout is on.
pub fn head(dir: &Path) -> String {
    git(dir, &["rev-parse", "HEAD"])
}

/// Whether the repository at `dir` has the local branch.
pub fn has_branch(dir: &Path, branch: &str) -> bool {
    try_git(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_ok()
}

/// A remote with one commit on `main`, and optionally the project registered from its URL.
pub struct Fixture {
    tmp: TempDir,
    /// The bare repository that stands for the forge.
    pub remote: PathBuf,
    /// A developer's clone, used to move the remote.
    pub seed: PathBuf,
    /// The crate under test, with its workspaces in the temporary folder.
    pub checkouts: SharedWorktrees,
    /// The project, registered from the remote's `file://` URL.
    pub project: Project,
}

/// A remote and a developer's clone of it, without a registered project.
pub struct Remote {
    pub tmp: TempDir,
    pub remote: PathBuf,
    pub seed: PathBuf,
}

impl Remote {
    pub fn new(label: &str) -> Self {
        let tmp = TempDir::new(label);
        let remote = tmp.path().join("remotes").join("acme").join("widgets.git");
        std::fs::create_dir_all(&remote).expect("the remote folder");
        git(
            &remote,
            &["init", "--quiet", "--bare", "--initial-branch=main"],
        );
        let seed = tmp.path().join("seed");
        std::fs::create_dir_all(&seed).expect("the seed folder");
        git(&seed, &["init", "--quiet", "--initial-branch=main"]);
        write(&seed.join("README.md"), "# widgets\n");
        write(&seed.join("docs/guide.md"), "one\ntwo\nthree\n");
        write(
            &seed.join("src/lib.rs"),
            "pub fn widget() -> u32 {\n    1\n}\n",
        );
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "--quiet", "-m", "initial"]);
        git(
            &seed,
            &["remote", "add", "origin", &remote.to_string_lossy()],
        );
        git(&seed, &["push", "--quiet", "origin", "main"]);
        Self { tmp, remote, seed }
    }

    /// The remote's `file://` URL.
    pub fn url(&self) -> String {
        format!("file://{}", self.remote.display())
    }

    /// Where the engine keeps its clones and worktrees in this test.
    pub fn workspaces(&self) -> PathBuf {
        self.tmp.path().join("foundry").join("workspaces")
    }
}

impl Fixture {
    pub async fn new(label: &str) -> Self {
        let Remote { tmp, remote, seed } = Remote::new(label);
        let checkouts = SharedWorktrees::open(tmp.path().join("foundry").join("workspaces"))
            .expect("the workspaces");
        let url = format!("file://{}", remote.display());
        let registration = checkouts
            .register(RegisterProject {
                source: &url,
                base_branch: None,
            })
            .await
            .expect("the project registers");
        assert!(registration.cloned);
        Self {
            tmp,
            remote,
            seed,
            checkouts,
            project: registration.project,
        }
    }

    /// The temporary folder everything lives in.
    pub fn root(&self) -> &Path {
        self.tmp.path()
    }

    /// The project's clone.
    pub fn source(&self) -> &Path {
        &self.project.default_cwd
    }

    /// Add a commit to `main` on the remote, as another developer would; returns it.
    pub fn advance_main(&self, file: &str, content: &str) -> String {
        git(&self.seed, &["checkout", "--quiet", "main"]);
        git(
            &self.seed,
            &["pull", "--quiet", "--ff-only", "origin", "main"],
        );
        let made = commit(&self.seed, file, content, &format!("add {file}"));
        git(&self.seed, &["push", "--quiet", "origin", "main"]);
        made
    }

    /// Merge a pushed branch into `main` on the remote with a merge commit.
    pub fn merge_into_main(&self, branch: &str) {
        git(&self.seed, &["checkout", "--quiet", "main"]);
        git(&self.seed, &["fetch", "--quiet", "origin"]);
        git(
            &self.seed,
            &["merge", "--quiet", "--ff-only", "origin/main"],
        );
        git(
            &self.seed,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "merge",
                &format!("origin/{branch}"),
            ],
        );
        git(&self.seed, &["push", "--quiet", "origin", "main"]);
    }

    /// Land a pushed branch on `main` as one squashed commit, as a forge's squash merge does.
    pub fn squash_into_main(&self, branch: &str) {
        git(&self.seed, &["checkout", "--quiet", "main"]);
        git(&self.seed, &["fetch", "--quiet", "origin"]);
        git(
            &self.seed,
            &["merge", "--quiet", "--ff-only", "origin/main"],
        );
        git(
            &self.seed,
            &["merge", "--quiet", "--squash", &format!("origin/{branch}")],
        );
        git(&self.seed, &["commit", "--quiet", "-m", "squashed"]);
        git(&self.seed, &["push", "--quiet", "origin", "main"]);
    }
}
