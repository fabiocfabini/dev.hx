//! Workspace discovery: nearest ancestor holding a Dev Container config.

use std::path::{Path, PathBuf};

/// The resolved config file inside `root`, preferring `.devcontainer/devcontainer.json`.
pub fn config_in(root: &Path) -> Option<PathBuf> {
    let nested = root.join(".devcontainer").join("devcontainer.json");
    if nested.is_file() {
        return Some(nested);
    }
    let flat = root.join(".devcontainer.json");
    flat.is_file().then_some(flat)
}

/// Walk up from `start` (canonicalised) to the first directory with a config.
pub fn find_root(start: &Path) -> Option<PathBuf> {
    let mut dir = start.canonicalize().ok()?;
    loop {
        if config_in(&dir).is_some() {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_nearest_config_and_prefers_nested() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("ws");
        std::fs::create_dir_all(root.join(".devcontainer")).unwrap();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join(".devcontainer/devcontainer.json"), "{}").unwrap();
        std::fs::write(root.join(".devcontainer.json"), "{}").unwrap();
        let found = find_root(&root.join("a/b")).unwrap();
        assert_eq!(found, root.canonicalize().unwrap());
        assert!(config_in(&found)
            .unwrap()
            .ends_with(".devcontainer/devcontainer.json"));
    }

    #[test]
    fn none_without_config() {
        let t = tempfile::tempdir().unwrap();
        // tempdir's ancestors are not expected to contain a devcontainer config.
        assert!(config_in(t.path()).is_none());
    }
}
