//! Host ↔ container path mapping.

use std::path::{Component, Path, PathBuf};

/// Lexically normalise `.` and `..` (the path may not exist yet).
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for c in path.components() {
        match c {
            Component::RootDir | Component::Prefix(_) | Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(p) => out.push(p),
        }
    }
    out
}

/// Resolve symlinks in the longest existing directory prefix, keeping the
/// non-existent tail as is. A logical `$PWD` then matches the physical root.
fn physical(path: &Path) -> PathBuf {
    let mut head = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !head.is_dir() {
        match head.file_name() {
            Some(name) => tail.push(name.to_os_string()),
            None => break,
        }
        if !head.pop() {
            break;
        }
    }
    let mut out = head.canonicalize().unwrap_or(head);
    for t in tail.iter().rev() {
        out.push(t);
    }
    out
}

/// `path` (absolute, or relative to `cwd`) relative to `root`: `"."` for the root
/// itself, `None` when outside the workspace.
pub fn rel_path(root: &Path, cwd: &Path, path: &Path) -> Option<String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let abs = physical(&normalize(&abs));
    let rel = abs.strip_prefix(root).ok()?;
    if rel.as_os_str().is_empty() {
        Some(".".into())
    } else {
        Some(rel.to_string_lossy().into_owned())
    }
}

/// Container path for a workspace-relative path.
pub fn remote_path(remote_root: &str, rel: &str) -> String {
    if rel == "." {
        remote_root.to_string()
    } else {
        format!("{}/{}", remote_root.trim_end_matches('/'), rel)
    }
}

/// Split an optional `:line[:col]` suffix off `arg`, unless a file with the
/// full name exists (relative to `cwd`).
pub fn split_position(arg: &str, cwd: &Path) -> (String, String) {
    if cwd.join(arg).exists() {
        return (arg.to_string(), String::new());
    }
    let mut base = arg;
    let mut suffix_start = arg.len();
    for _ in 0..2 {
        match base.rfind(':') {
            Some(i)
                if i + 1 < base.len()
                    && i > 0
                    && base[i + 1..].bytes().all(|b| b.is_ascii_digit()) =>
            {
                suffix_start = i;
                base = &base[..i];
            }
            _ => break,
        }
    }
    if base.is_empty() || base.ends_with(':') {
        return (arg.to_string(), String::new());
    }
    (
        arg[..suffix_start].to_string(),
        arg[suffix_start..].to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_dots() {
        assert_eq!(normalize(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
        assert_eq!(normalize(Path::new("/../x")), PathBuf::from("/x"));
    }

    #[test]
    fn maps_relative_absolute_and_root() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        let cwd = root.join("src");
        assert_eq!(
            rel_path(&root, &cwd, Path::new("main.rs")).unwrap(),
            "src/main.rs"
        );
        assert_eq!(rel_path(&root, &cwd, Path::new("..")).unwrap(), ".");
        assert_eq!(
            rel_path(&root, &cwd, &root.join("new dir/x.rs")).unwrap(),
            "new dir/x.rs"
        );
        assert!(rel_path(&root, &cwd, Path::new("/etc/hostname")).is_none());
    }

    #[test]
    fn remote_join() {
        assert_eq!(remote_path("/workspaces/ws", "."), "/workspaces/ws");
        assert_eq!(
            remote_path("/workspaces/ws", "a b/c"),
            "/workspaces/ws/a b/c"
        );
    }

    #[test]
    fn position_suffixes() {
        let cwd = Path::new("/nonexistent-dir-for-test");
        assert_eq!(
            split_position("main.rs:12:3", cwd),
            ("main.rs".into(), ":12:3".into())
        );
        assert_eq!(
            split_position("main.rs:12", cwd),
            ("main.rs".into(), ":12".into())
        );
        assert_eq!(
            split_position("main.rs", cwd),
            ("main.rs".into(), String::new())
        );
        assert_eq!(split_position("a:b", cwd), ("a:b".into(), String::new()));
        assert_eq!(split_position(":12", cwd), (":12".into(), String::new()));
    }
}
