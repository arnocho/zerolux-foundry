<p align="center">
  <a href="https://zerolux-foundry.com"><img src="docs/assets/zerolux-foundry.svg" alt="zerolux-foundry, software factory engine" width="100%"></a>
</p>

<p align="center">
  <a href="https://zerolux-foundry.com"><img src="https://img.shields.io/badge/website-zerolux--foundry.com-FF4700?style=flat-square&amp;labelColor=18171E" alt="website: zerolux-foundry.com"></a>
  <a href="https://zerolux-foundry.com/docs.html"><img src="https://img.shields.io/badge/docs-guides-FF4700?style=flat-square&amp;labelColor=18171E" alt="docs: guides"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-55545D?style=flat-square&amp;labelColor=18171E" alt="license: MIT"></a>
  <a href="docs/status.md"><img src="https://img.shields.io/badge/release-0.1.0-55545D?style=flat-square&amp;labelColor=18171E" alt="release: 0.1.0"></a>
  <a href="engine/Cargo.toml"><img src="https://img.shields.io/badge/Rust-1.100%2B-55545D?style=flat-square&amp;labelColor=18171E&amp;logo=rust&amp;logoColor=white" alt="Rust: 1.100+"></a>
  <a href="console/package.json"><img src="https://img.shields.io/badge/Node.js-26-55545D?style=flat-square&amp;labelColor=18171E&amp;logo=nodedotjs&amp;logoColor=white" alt="Node.js: 26"></a>
</p>

# From a ticket to a reviewed commit

Write a ticket. Coding agents plan and build the change in a separate Git checkout, Foundry runs your tests, and a fresh agent reviews the exact commit that passed. You follow each step in a local console and decide what to publish.

[Website](https://zerolux-foundry.com) · [Documentation](https://zerolux-foundry.com/docs.html) · [Quick start](#quick-start) · [License](#license)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/console-dark.webp">
  <img src="docs/assets/console-light.webp" alt="The Foundry console. Tickets move through five columns: intake, build, check, merge and merged. A side panel lists one failed ticket and one waiting for an answer." width="100%">
</picture>

The latest console, in demo mode with made-up tickets. The bundled workflow stops after the review. Publishing and merging are yours.

## How it works

| Step | What happens |
| --- | --- |
| Plan | An agent reads the relevant files and lists the risks and the cases to test. |
| Build | Another agent makes the change and records it in one commit. |
| Test | Foundry runs `scripts/check` from your project, or its Node and Python tests. No tests means the run fails. |
| Review | A fresh agent compares the ticket, the diff and the tests on that same commit, then answers `approved`, `changes` or `decision`. |

`changes` comes with findings to send back in a new run. `decision` means the ticket leaves a question that only you can settle.

## Quick start

Use a Linux environment you can throw away. You need Git with your name and email set, a C compiler, Rust 1.100 or later, Node.js 26, Bun, Python 3, and the command lines of [GitHub](https://cli.github.com) (`gh`) and [Codex](https://github.com/openai/codex) (`codex`).

### 1. Install Foundry

```sh
git clone https://github.com/arnocho/zerolux-foundry.git
cd zerolux-foundry
(cd console && npm ci --ignore-scripts && npm run build)
(cd engine && cargo build --locked -p foundry-cli)
```

### 2. Connect GitHub

Sign in, then clone the project you want to work on. Choose SSH when `gh` asks for a protocol, so Foundry can also read your private repositories.

```sh
gh auth login
gh repo clone YOUR-ACCOUNT/my-project ~/my-project
```

### 3. Connect your agent

Foundry runs Codex with your account. Set a model you have access to in [config/run-config.yaml](config/run-config.yaml).

```sh
codex login
```

### 4. Start a ticket

Register your project and start the service. Leave this terminal open.

```sh
scripts/local project add ~/my-project
scripts/local serve --offline
```

From a second terminal, in the Foundry folder, describe the change:

```sh
scripts/local item start issue-1 --workflow deliver \
  --inputs '{"request":"Fix the counter when the list is empty and add a regression test."}'
```

Open the console at `http://127.0.0.1:3200`, or ask for the state of the ticket:

```sh
scripts/local item show issue-1
```

When the review answers `approved`, follow [Review and publish](https://zerolux-foundry.com/docs.html#relire) to check the commit, push it and open the pull request.

### Try the console without an agent

This only needs Node.js. The console opens at `http://127.0.0.1:5181` with made-up tickets.

```sh
cd console
npm ci --ignore-scripts
npm run dev:mock
```

## Documentation

The guides are on [zerolux-foundry.com/docs.html](https://zerolux-foundry.com/docs.html). They are in French for now.

| Guide | What it covers |
| --- | --- |
| [Quick start](https://zerolux-foundry.com/docs.html#demarrage) | The same steps, with links to the next guides |
| [Prepare a project](https://zerolux-foundry.com/docs.html#projet) | Tests Foundry can run and the state your repository needs |
| [Write a good ticket](https://zerolux-foundry.com/docs.html#rediger) | What to put in a request |
| [Review and publish](https://zerolux-foundry.com/docs.html#relire) | Verdicts, checking the commit, opening the pull request |
| [Choose the models](https://zerolux-foundry.com/docs.html#regler) | Model and effort for each role |
| [Protect the installation](https://zerolux-foundry.com/docs.html#proteger) | Access, accounts and network |
| [Fix a blocked ticket](https://zerolux-foundry.com/docs.html#depanner) | Common errors and what to do |
| [Commands](https://zerolux-foundry.com/docs.html#commandes) | The whole command line |

In this repository, read the [operating notes](docs/operations.md), the [workflow notes](packs/software/README.md) and the [release status](docs/status.md).

## What is in the repository

| Folder | Content |
| --- | --- |
| [engine](engine) | The engine and the `foundry` command, in ten Rust crates |
| [console](console) | The operator console, in React and TypeScript |
| [packs/software](packs/software) | The `deliver` workflow and its instructions for each agent |
| [config](config) | Service settings and the model used by each role |
| [programs](programs) | Python reports on reviews and merges |
| [scripts](scripts) | The `scripts/local` launcher and the check to run before publishing |

## Before you run it

Agents and tests run with the rights of your user account: files, network and signed-in tools included. Only use projects you trust. The console has no login, so keep it on your own machine. The [trust boundary](docs/operations.md#trust-boundary) explains what Foundry does and does not protect.

This is a developer release. Its tests pass in the Linux build environment, but a complete live run from a fresh public clone has not been verified yet. The [release status](docs/status.md) lists what was checked.

## License

zerolux-foundry is released under the [MIT License](LICENSE).
