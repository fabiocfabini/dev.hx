//! Trusted workspaces: one absolute path per line.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub struct TrustStore {
    file: PathBuf,
}

impl TrustStore {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            file: state_dir.join("trusted"),
        }
    }

    fn entries(&self) -> Vec<String> {
        fs::read_to_string(&self.file)
            .map(|s| s.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    pub fn is_trusted(&self, root: &Path) -> bool {
        let root = root.to_string_lossy();
        self.entries().iter().any(|l| *l == root)
    }

    pub fn add(&self, root: &Path) -> std::io::Result<()> {
        if self.is_trusted(root) {
            return Ok(());
        }
        if let Some(dir) = self.file.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file)?;
        writeln!(f, "{}", root.display())
    }

    pub fn remove(&self, root: &Path) -> std::io::Result<()> {
        if !self.file.exists() {
            return Ok(());
        }
        let root = root.to_string_lossy();
        let kept: Vec<String> = self.entries().into_iter().filter(|l| *l != root).collect();
        let tmp = self.file.with_extension("tmp");
        let mut body = kept.join("\n");
        if !body.is_empty() {
            body.push('\n');
        }
        fs::write(&tmp, body)?;
        fs::rename(tmp, &self.file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_check_remove() {
        let t = tempfile::tempdir().unwrap();
        let store = TrustStore::new(&t.path().join("state"));
        let ws = Path::new("/home/me/my project");
        assert!(!store.is_trusted(ws));
        store.add(ws).unwrap();
        store.add(ws).unwrap();
        assert!(store.is_trusted(ws));
        assert!(!store.is_trusted(Path::new("/home/me/my")));
        assert_eq!(store.entries().len(), 1);
        store.remove(ws).unwrap();
        assert!(!store.is_trusted(ws));
    }
}
