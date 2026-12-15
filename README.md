# ![zerolux-foundry](docs/assets/zerolux-foundry.svg)

Run a software ticket in a dedicated Git checkout, follow its progress in a local console and inspect the exact commit a reviewer approved.

This first developer release includes ten Rust crates, a React console, an independent TypeScript API for workflow scripts and a software workflow. The bundled workflow plans a change, implements it, runs project tests and starts a fresh Codex review. Review results are `approved`, `changes` or `decision`. Publication and merging are separate operator actions.

## Quick start

Use a trusted, disposable Linux development environment with Rust 1.100+, Git, Python 3, Bun, Node.js 26, npm and an authenticated Codex CLI. The example uses GPT-6 Astra at high effort. Set a model available to your account in [config/run-config.yaml](config/run-config.yaml). Review the [trust boundary](docs/operations.md) before running code.

```sh
(cd console && npm ci --ignore-scripts && npm run build)
(cd engine && cargo build --locked -p foundry-cli)
scripts/local pack check packs/software
scripts/local project add /absolute/path/to/your/trusted/project
scripts/local serve --offline
```

Open [the console](http://127.0.0.1:3200). From another terminal in this repository, start one ticket against a project that has a clean base commit and a test command.

```sh
scripts/local item start issue-1 --workflow deliver --inputs '{"request":"Fix the empty list count and add a regression test. Commit the change locally."}'
scripts/local status --json
```

The workflow uses `scripts/check` in the target project when executable. Otherwise it runs Node tests in `tests/*.test.mjs` and Python tests in `tests/test_*.py`. A missing test suite fails verification. Only run trusted tests.

For a console demo with synthetic data use `cd console && npm run dev:mock`. For development, read the [workspace guide](docs/operations.md) and [workflow notes](packs/software/README.md).

## Scope

The GitHub client, journal, holds, identity policy, scheduling, checkout guards, local HTTP API and command line are included. The example pack starts from supplied issue text. It does not subscribe to repository events, push commits, approve its own changes on GitHub or deploy software. Some console views require richer workflows to populate historical data. No credentials, project registrations, production histories or prebuilt images are included.
