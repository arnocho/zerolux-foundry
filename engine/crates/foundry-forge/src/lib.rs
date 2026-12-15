#![forbid(unsafe_code)]

mod b64;
mod cli;
mod client;
mod credentials;
mod digest;
mod error;
mod forge;
mod github;
mod help;
pub mod model;
pub mod poll;
mod remote;
mod request;
#[cfg(feature = "testing")]
pub mod testing;

pub use cli::{
    CliHost, DECLARED_OPERATIONS_ENV, MergeFacts, MergeRecord, NoRecorder, RUN_ID_ENV, RunRecorder,
    run_forge_cli,
};
pub use client::{ForgeClient, NewPullRequest};
pub use credentials::{CredentialEnv, Secret, TOKEN_ENV};
pub use digest::sha256_hex;
pub use error::{ErrorKind, ForgeError, ForgeFailure};
pub use forge::{
    CallContext, CheckAnswer, CheckPassed, CheckRefusal, Forge, ForgeAnswer, ForgeFuture,
    ForgeResponse, ForgeTransport, ItemRecord, OperationAudit, ResponseResult, connect,
};
pub use github::{GITHUB_HOST, GithubConfig, GithubForge};
pub use help::forge_help;
pub use model::{ForgeRequest, ForgeValue, ItemRef, RepoRef, SubjectKind, SubjectRef};
pub use remote::{remote_host, repo_from_remote};
pub use request::{
    ATTACHMENT_MAX_BYTES, CHECKS_LOGS_DEFAULT_BYTES, CHECKS_LOGS_MAX_BYTES, CheckRequest,
    CheckTarget, InvalidRequest, Issue, NOT_PORTED, OPERATIONS, REPO_OVERVIEW_DEFAULT_LIMIT,
    REPO_OVERVIEW_MAX_LIMIT, WORKITEM_SEARCH_DEFAULT_LIMIT, WORKITEM_SEARCH_MAX_LIMIT,
    is_known_operation, parse_check, parse_request,
};
