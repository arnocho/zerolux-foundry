use sha2::{Digest, Sha256};

/// The prefix of every branch the engine generates. It is the original, kept so a branch reads
/// the same before and after the move to this engine.
pub const TASK_BRANCH_PREFIX: &str = "foundry/task-";

/// The longest slug used as is; a longer one is cut and given a hash.
const SLUG_MAX: usize = 50;
/// How much of a long slug is kept before the hash.
const SLUG_KEPT: usize = 33;
/// How many hex digits of the identifier's sha256 follow a cut slug.
const HASH_DIGITS: usize = 16;

/// What names the fresh branch of a run: its workflow's name and the first eight characters
/// of its id.
pub fn run_identifier(workflow_name: &str, run_id: &str) -> String {
    let short: String = run_id.chars().take(8).collect();
    format!("{workflow_name}-{short}")
}

/// The branch generated for `identifier`: `foundry/task-<slug>`, where a slug longer than 50
/// characters keeps its first 33 and gains the first 16 hex digits of the identifier's
/// sha256.
pub fn task_branch(identifier: &str) -> String {
    let slug = slugify(identifier);
    if slug.len() <= SLUG_MAX {
        return format!("{TASK_BRANCH_PREFIX}{slug}");
    }
    let hash = sha256_hex(identifier.as_bytes());
    format!(
        "{TASK_BRANCH_PREFIX}{}-{}",
        &slug[..SLUG_KEPT],
        &hash[..HASH_DIGITS]
    )
}

/// Whether `branch` is one the engine generated, as opposed to a branch someone named.
pub fn is_task_branch(branch: &str) -> bool {
    branch.starts_with(TASK_BRANCH_PREFIX)
}

/// Lower-case, every run of other characters turned into one `-`, none at either end.
fn slugify(input: &str) -> String {
    let mut slug = String::with_capacity(input.len());
    let mut pending_dash = false;
    for c in input.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if pending_dash && !slug.is_empty() {
                slug.push('-');
            }
            pending_dash = false;
            slug.push(c);
        } else {
            pending_dash = true;
        }
    }
    slug
}

/// The lower-case hex sha256 of `bytes`.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Lower-case hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Branch names read from the reference installation's database
    /// (`remote_agent_isolation_environments.workflow_id` and `branch_name`).
    #[test]
    fn long_and_short_identifiers_remain_stable() {
        let recorded = [
            (
                "zerolux/software:order-541fbe72",
                "foundry/task-zerolux-software-order-541fbe72",
            ),
            (
                "zerolux/software:triage-4c83aacd",
                "foundry/task-zerolux-software-triage-4c83aacd",
            ),
            (
                "zerolux/software:landgate-f1c1925f-c9a6-407c-9730-cff1bf53c3d0",
                "foundry/task-zerolux-software-landgate-f1c1925-08bccb3b05b1c362",
            ),
            (
                "zerolux/software:triage-40b325d4",
                "foundry/task-zerolux-software-triage-40b325d4",
            ),
        ];
        for (identifier, branch) in recorded {
            assert_eq!(task_branch(identifier), branch);
        }
    }

    #[test]
    fn short_identifiers_are_slugs() {
        assert_eq!(
            task_branch("software:stage-build-0a1b2c3d"),
            "foundry/task-software-stage-build-0a1b2c3d"
        );
        assert_eq!(
            task_branch("  Fix: the_Thing!! "),
            "foundry/task-fix-the-thing"
        );
        assert_eq!(task_branch("Été"), "foundry/task-t");
        // Exactly fifty characters is still a plain slug.
        let fifty = "a".repeat(50);
        assert_eq!(task_branch(&fifty), format!("foundry/task-{fifty}"));
        let fifty_one = "a".repeat(51);
        assert_eq!(
            task_branch(&fifty_one).len(),
            "foundry/task-".len() + 33 + 1 + 16
        );
    }

    #[test]
    fn a_run_names_its_branch_by_workflow_and_short_id() {
        assert_eq!(
            run_identifier("software:order", "541fbe72-1111-4222-8333-444455556666"),
            "software:order-541fbe72"
        );
        assert!(is_task_branch(&task_branch("software:order-541fbe72")));
        assert!(!is_task_branch("feature/login"));
    }
}
