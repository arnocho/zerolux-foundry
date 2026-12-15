//! What every test file shares: a fake GitHub with one repository and a client on it.

// Each test file uses its own part of this module.
#![allow(dead_code)]

use foundry_forge::testing::FakeGithub;
use foundry_forge::{ForgeClient, ItemRef, RepoRef, SubjectRef};

/// The repository every test works in.
pub const REPO: &str = "acme/widgets";

/// A fake GitHub, a client on it and the repository it serves.
pub struct Bench {
    pub fake: FakeGithub,
    pub forge: ForgeClient,
    pub repo: RepoRef,
}

/// Start a fake with the test repository and connect to it.
pub async fn bench() -> Bench {
    let fake = FakeGithub::start()
        .await
        .expect("the fake binds a local port");
    let repo = fake.repo(REPO);
    let forge = fake.client().expect("the HTTP client builds");
    Bench { fake, forge, repo }
}

impl Bench {
    pub fn item(&self, number: u64) -> ItemRef {
        ItemRef::new(self.repo.clone(), number)
    }

    pub fn issue(&self, number: u64) -> SubjectRef {
        SubjectRef::issue(self.repo.clone(), number)
    }

    pub fn pr(&self, number: u64) -> SubjectRef {
        SubjectRef::pr(self.repo.clone(), number)
    }
}

/// A value as the CLI would print it, for assertions on the wire shape.
pub fn wire(value: &impl serde::Serialize) -> serde_json::Value {
    serde_json::to_value(value).expect("forge values serialize")
}
