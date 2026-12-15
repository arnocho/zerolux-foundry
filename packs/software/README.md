# Software workflow

`foundry-plugin.json` registers `deliver`. Pass an item key, a required `request` and optional `feedback` with previous findings. The workflow starts with a new checkout. Supply previous changes explicitly when a follow-up needs them.

1. The planner identifies implementation risks and test cases.
2. The builder writes a commit and reports its full revision.
3. The shell checks the tree before and after the repository tests.
4. A separate reviewer inspects the request, diff, tests and revision. It can ask for changes or identify a decision the operator needs to make.

`scripts/check-reviewed JOURNAL RUN_ID BASE_SHA` checks the database, working tree and Git ancestry. It prints the head only for an approval with no findings, a single commit on the supplied base and matching build, test and review revisions. Obtain the expected base from a trusted source outside the worker. Before any remote action check the repository, current base, head, required CI and branch rules again. This local receipt provides evidence inside a trusted installation. It is not a cryptographic attestation.

The tests use a separate miniature graph in `engine/fixtures`. It exercises schedule transitions, simulated GitHub events and script execution without model credentials.
