//! The error a pack fails to load with.

use std::path::{Path, PathBuf};

/// Why a pack could not be loaded: the file, the key inside it when one is at fault, and what
/// is wrong with it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.render())]
pub struct LoadError {
    /// The file at fault, relative to the pack folder when it lies inside it.
    pub file: PathBuf,
    /// The key at fault, as a dotted path (`bindings.order.capacity`), when one is.
    pub key: Option<String>,
    /// What is wrong.
    pub message: String,
}

impl LoadError {
    /// An error about a whole file.
    pub fn file(file: impl AsRef<Path>, message: impl Into<String>) -> Self {
        Self {
            file: file.as_ref().to_path_buf(),
            key: None,
            message: message.into(),
        }
    }

    /// An error about one key of a file.
    pub fn key(file: impl AsRef<Path>, key: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            file: file.as_ref().to_path_buf(),
            key: Some(key.into()),
            message: message.into(),
        }
    }

    fn render(&self) -> String {
        match &self.key {
            Some(key) => format!("{}: {key}: {}", self.file.display(), self.message),
            None => format!("{}: {}", self.file.display(), self.message),
        }
    }
}
