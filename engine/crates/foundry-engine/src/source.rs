//! Run-local source capture. Never follow links or include environment files.
use super::{invalid, pack};
use foundry_store::Result;
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

fn visit(from: &Path, to: Option<&Path>, hash: &mut Sha256) -> Result<()> {
    if !fs::symlink_metadata(from)?.is_dir() {
        return Err(invalid("Invalid workflow source root"));
    }
    if let Some(to) = to {
        fs::create_dir(to)?
    }
    let mut entries = fs::read_dir(from)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| invalid("Invalid source filename"))?;
        if name.starts_with(".env") || matches!(name, ".git" | ".DS_Store") {
            continue;
        }
        let kind = e.file_type()?;
        let dst = to.map(|d| d.join(name));
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        if kind.is_dir() {
            hash.update([1]);
            visit(&e.path(), dst.as_deref(), hash)?;
        } else if kind.is_file() {
            hash.update([2]);
            let bytes = fs::read(e.path())?;
            let mode = e.metadata()?.permissions().mode() & 0o777;
            hash.update(mode.to_le_bytes());
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(&bytes);
            if let Some(path) = dst {
                fs::write(&path, bytes)?;
                fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
            }
        } else {
            return Err(invalid("Workflow source contains a link or special file"));
        }
    }
    hash.update([0]);
    Ok(())
}
pub(super) fn digest(from: &Path, to: Option<&Path>) -> Result<String> {
    let mut hash = Sha256::new();
    visit(from, to, &mut hash)?;
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub(super) fn capture(installed: &Path, run: &Path, expected: &str) -> Result<()> {
    let path = run.join("pack");
    if !path.try_exists()? {
        let tmp = run.join(format!("pack-{}", uuid::Uuid::new_v4()));
        if digest(installed, Some(&tmp))? != expected {
            return Err(invalid(
                "Installed workflow source changed during service execution",
            ));
        }
        fs::rename(tmp, &path)?;
    }
    if digest(&path, None)? != expected {
        return Err(invalid("Workflow capture differs from the installation"));
    }
    Ok(())
}

pub(super) fn restore(run: &Path, expected: &str) -> Result<pack::Pack> {
    let path = run.join("pack");
    if digest(&path, None).as_deref().ok() != Some(expected) {
        return Err(invalid(
            "The run's captured workflow source is missing or altered",
        ));
    }
    pack::load(path).map_err(|_| invalid("Cannot load captured workflow source"))
}

#[test]
fn capture_is_independent_of_installed_files_and_rejects_replacement() {
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let original = root.join("installed");
    let run = root.join("run");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir(&run).unwrap();
    let pack = std::env::var_os("FOUNDRY_TEST_PACK").unwrap();
    let expected = digest(Path::new(&pack), Some(&original)).unwrap();
    capture(&original, &run, &expected).unwrap();
    fs::remove_dir_all(original).unwrap();
    assert!(
        restore(&run, &expected)
            .unwrap()
            .workflow("triage")
            .is_some()
    );
    fs::write(run.join("pack/triage/triage.yaml"), "changed").unwrap();
    assert!(restore(&run, &expected).is_err());
    fs::remove_dir_all(root).unwrap();
}
