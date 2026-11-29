//! Helpers shared by the tests that run the binary.
#![cfg(feature = "binary")]

use std::fs;
use std::path::{Path, PathBuf};

/// A temporary directory. It deletes itself on drop.
pub struct TempDir {
    root: PathBuf,
}

impl TempDir {
    /// Creates an empty directory. `name` must be unique among the tests.
    pub fn new(name: &str) -> TempDir {
        let root =
            std::env::temp_dir().join(format!("photo_sort_it_{}_{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp dir");
        TempDir { root }
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Creates a file with the given content and returns its path.
    pub fn file(&self, relative: &str, content: &[u8]) -> PathBuf {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&path, content).expect("write file");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
