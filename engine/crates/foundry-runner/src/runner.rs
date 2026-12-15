//! The crate's entry point: one [`Runner`] per installation runs every node.

use std::path::PathBuf;
use std::sync::Arc;

use crate::claude::ClaudeConfig;
use crate::launcher::{LocalLauncher, NODE_OUTPUT_MAX_BYTES, ProcessLauncher};
use crate::model::ModelProfile;
use crate::retry::RetryTiming;

/// How this installation runs nodes.
#[derive(Debug, Clone)]
pub struct RunnerConfig {
    /// How the `claude` binary is run.
    pub claude: ClaudeConfig,
    /// Codex CLI. Used only when selected by the model profile.
    pub codex: PathBuf,
    /// The `bun` executable that runs script nodes and the host bridge client: an
    /// absolute path, or a name looked up on the step's `PATH`.
    pub bun: PathBuf,
    /// The `bash` executable that runs bash nodes.
    pub bash: PathBuf,
    /// The installation's model aliases and tiers.
    pub models: ModelProfile,
    /// The delays of the patient retry classes.
    pub retry_timing: RetryTiming,
    /// True (the default) to run a failed node again as its `retry:` policy says. False
    /// runs every node once, for a caller that keeps the retry loop itself
    /// ([`crate::retry::RetryState`]).
    pub retries: bool,
    /// The most a script or bash node may write to each of stdout and stderr.
    pub max_output_bytes: usize,
    /// Where the raw lines of agent turns are kept, one JSONL file per node attempt
    /// (`$FOUNDRY_HOME/streams`); `None` keeps none.
    pub stream_dir: Option<PathBuf>,
    /// Where the host bridge makes its sockets; the system's temporary directory when
    /// `None`. A socket path holds about a hundred bytes, so keep it short.
    pub socket_dir: Option<PathBuf>,
}

impl RunnerConfig {
    /// The reference defaults, with the `claude` binary at `claude_binary` and `bun` and
    /// `bash` looked up on each step's `PATH`.
    pub fn new(claude_binary: impl Into<PathBuf>) -> Self {
        Self {
            claude: ClaudeConfig::new(claude_binary),
            codex: PathBuf::from("codex"),
            bun: PathBuf::from("bun"),
            bash: PathBuf::from("bash"),
            models: ModelProfile::new(),
            retry_timing: RetryTiming::default(),
            retries: true,
            max_output_bytes: NODE_OUTPUT_MAX_BYTES,
            stream_dir: None,
            socket_dir: None,
        }
    }
}

/// Runs the nodes of workflows: [`Runner::run_command`], [`Runner::run_script`] and
/// [`Runner::run_bash`]. Every process it starts goes through its [`ProcessLauncher`].
#[derive(Clone)]
pub struct Runner {
    pub(crate) config: RunnerConfig,
    pub(crate) launcher: Arc<dyn ProcessLauncher>,
}

impl Runner {
    /// A runner that starts processes through `launcher`.
    pub fn new(config: RunnerConfig, launcher: Arc<dyn ProcessLauncher>) -> Self {
        Self { config, launcher }
    }

    /// A runner that starts processes on this machine, as the engine's own user.
    pub fn local(config: RunnerConfig) -> Self {
        Self::new(config, Arc::new(LocalLauncher))
    }

    /// The configuration this runner was made with.
    pub fn config(&self) -> &RunnerConfig {
        &self.config
    }
}

impl std::fmt::Debug for Runner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runner")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}
