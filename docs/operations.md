# Operating a local installation

## Trust boundary

Keep the service on loopback. The API has no login. Local processes can reach it. A workflow runs executable code with the service user's access to repositories, the network, tool logins and files. Only use projects and contributors you trust. Use a disposable user and minimal credentials. Do not mount a Docker socket or unrelated home directories. Offline mode stops forge polling and quality reads. It cannot stop code from accessing the network, and a real agent turn still reaches the model provider.

The profile resolves a model and an effort for each role. The Codex driver uses a workspace sandbox in normal use and refuses tool restrictions or budgets it cannot enforce. Never enable the outer-container mode on a shared host. There is no credential broker. GitHub calls use an optional service credential. Project policies name the variables they need.

## State and recovery

`scripts/local` uses a private data directory under the current user's local share folder. Override `FOUNDRY_HOME` with an absolute path for another installation. Each installation owns a SQLite journal, repository workspaces and run artifacts. Only one serving process may own the journal.

Use `scripts/local hold set --reason "Maintenance"` to suspend admission, `scripts/local hold list` to inspect it and `scripts/local hold lift ID` when ready. Active work continues. `scripts/local backup` snapshots the database. Back up workspaces and streams separately. An interrupted workflow may need `scripts/local run resume ID` after checking for partial writes. A database restore cannot undo GitHub operations.

## Build and verification

```sh
export FOUNDRY_TEST_PACK="$PWD/engine/fixtures/packs/software"
(cd engine && cargo fmt --all --check)
(cd engine && cargo clippy --locked --workspace --all-targets -- -D warnings)
(cd engine && cargo test --locked --workspace)
(cd console && npm test && npm run build)
```

Run as a non-root user for workflow integration tests where possible. The local development helpers `scripts/dev` and `scripts/mac` are optional. The first expects a preconfigured build container named `zlf-dev` with Bun, Git, Python and the synchronization helper. It replaces its own source tree under `/work`. Use a dedicated build environment.

The public graph and script API have separate tests from the operator installation. The public workflow was exercised with a software ticket using the same workflow document and a different local manifest filename. Automated tests use fixtures. A live provider test spends account quota.

## Independent checks

A review can miss a defect. Keep project tests independent of the change author and run required CI outside the writable checkout. Verify the commit checked by CI and compare the resulting tree before merging. Treat a missing test result, a changed base or head, untracked work and any actionable finding as a reason to run another check.
