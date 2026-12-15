//! Files the engine writes for a step: a preload, a shim, a client. Each arrives whole or
//! not at all, so parallel nodes never read a partial copy.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Sixteen hexadecimal digits naming `content`: the FNV-1a hash of its bytes. It names a
/// file after what it holds; nothing relies on it against an adversary, so no
/// cryptographic digest is needed (Legacy uses the first 16 digits of a SHA-256 here).
pub(crate) fn content_tag(content: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in content.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Make sure `path` holds exactly `content` with `mode`: written beside it and renamed
/// into place, and left alone when it already matches.
pub(crate) fn install(path: &Path, content: &str, mode: u32) -> std::io::Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|existing| existing == content) {
        return Ok(());
    }
    let Some(directory) = path.parent() else {
        return Err(std::io::Error::other(
            "a file to install needs a parent directory",
        ));
    };
    std::fs::create_dir_all(directory)?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = directory.join(format!("{name}.{}.tmp", uuid::Uuid::new_v4()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temp)
        .and_then(|mut file| file.write_all(content.as_bytes()))
        .and_then(|()| std::fs::rename(&temp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_file_is_installed_once_with_its_mode() {
        let directory =
            std::env::temp_dir().join(format!("foundry-files-{}", uuid::Uuid::new_v4()));
        let path = directory.join("bin").join("tool");
        install(&path, "#!/bin/sh\n", 0o755).unwrap_or_else(|error| panic!("{error}"));
        install(&path, "#!/bin/sh\n", 0o755).unwrap_or_else(|error| panic!("{error}"));
        let mode = std::fs::metadata(&path)
            .map(|meta| meta.permissions().mode() & 0o777)
            .unwrap_or(0);
        assert_eq!(mode & 0o700, 0o700);
        install(&path, "#!/bin/sh\nexit 0\n", 0o755).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap_or_default(),
            "#!/bin/sh\nexit 0\n"
        );
        let entries = std::fs::read_dir(directory.join("bin"))
            .map(Iterator::count)
            .unwrap_or(0);
        assert_eq!(entries, 1, "no temporary file is left behind");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_tag_names_its_content() {
        assert_eq!(content_tag(""), "cbf29ce484222325");
        assert_eq!(content_tag("a"), "af63dc4c8601ec8c");
        assert_ne!(content_tag("preload a"), content_tag("preload b"));
    }
}
