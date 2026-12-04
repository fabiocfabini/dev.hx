//! Which host Helix config files to mirror into the container.
//!
//! Always `config.toml` and `languages.toml` (when present). Themes: by default
//! only the theme(s) `config.toml` selects, plus their `inherits` chain, and
//! only when they are user themes in `themes/`; built-in themes need nothing.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::util::Entry;
use crate::util::SyncThemes;

/// Host Helix config dir: `$XDG_CONFIG_HOME/helix` or `~/.config/helix`.
pub fn host_helix_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into())).join(".config")
        })
        .join("helix")
}

/// Theme names selected by `config.toml`: `theme = "x"` or
/// `theme = { light = "x", dark = "y", fallback = "z" }`.
pub fn selected_themes(config_toml: &str) -> Vec<String> {
    let Ok(table) = config_toml.parse::<toml::Table>() else {
        return Vec::new();
    };
    match table.get("theme") {
        Some(toml::Value::String(s)) => vec![s.clone()],
        Some(toml::Value::Table(t)) => t
            .values()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn valid_theme_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('/') && !name.contains('\\') && name != ".." && name != "."
}

/// User theme files needed for `names`, following `inherits` (cycle-safe).
pub fn theme_closure(themes_dir: &Path, names: &[String]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut queue: Vec<String> = names.to_vec();
    while let Some(name) = queue.pop() {
        if !valid_theme_name(&name) || found.contains(&name) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(themes_dir.join(format!("{name}.toml"))) else {
            continue; // built-in theme (or missing): nothing to copy
        };
        found.insert(name);
        if let Some(parent) = text.parse::<toml::Table>().ok().and_then(|t| {
            t.get("inherits")
                .and_then(|v| v.as_str().map(str::to_owned))
        }) {
            queue.push(parent);
        }
    }
    found
}

/// Files to mirror, as payload entries under `helix/`.
pub fn entries(helix_dir: &Path, themes: SyncThemes) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut push = |rel: &str| {
        if let Ok(data) = std::fs::read(helix_dir.join(rel)) {
            out.push(Entry {
                path: format!("helix/{rel}"),
                data,
                mode: 0o644,
            });
        }
    };
    push("config.toml");
    push("languages.toml");
    let themes_dir = helix_dir.join("themes");
    let names: BTreeSet<String> = match themes {
        SyncThemes::Current => {
            let cfg = std::fs::read_to_string(helix_dir.join("config.toml")).unwrap_or_default();
            theme_closure(&themes_dir, &selected_themes(&cfg))
        }
        SyncThemes::All => std::fs::read_dir(&themes_dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| {
                        e.file_name()
                            .to_str()
                            .and_then(|n| n.strip_suffix(".toml"))
                            .map(str::to_owned)
                    })
                    .filter(|n| valid_theme_name(n))
                    .collect()
            })
            .unwrap_or_default(),
    };
    for n in names {
        push(&format!("themes/{n}.toml"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn helix_dir() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        std::fs::create_dir_all(d.join("themes")).unwrap();
        std::fs::write(d.join("languages.toml"), "").unwrap();
        std::fs::write(d.join("themes/mine.toml"), "inherits = \"base\"\n").unwrap();
        std::fs::write(d.join("themes/base.toml"), "inherits = \"dark_plus\"\n").unwrap();
        std::fs::write(d.join("themes/loop_a.toml"), "inherits = \"loop_b\"\n").unwrap();
        std::fs::write(d.join("themes/loop_b.toml"), "inherits = \"loop_a\"\n").unwrap();
        std::fs::write(d.join("themes/unused.toml"), "").unwrap();
        t
    }

    fn paths(e: &[Entry]) -> Vec<String> {
        e.iter().map(|e| e.path.clone()).collect()
    }

    #[test]
    fn theme_selection_forms() {
        assert_eq!(selected_themes("theme = \"x\""), vec!["x"]);
        let mut v = selected_themes("[theme]\nlight = \"l\"\ndark = \"d\"\n");
        v.sort();
        assert_eq!(v, vec!["d", "l"]);
        assert!(selected_themes("[editor]\nline-number = \"relative\"").is_empty());
        assert!(selected_themes("not toml [").is_empty());
    }

    #[test]
    fn current_theme_with_inherits_chain_only() {
        let t = helix_dir();
        std::fs::write(t.path().join("config.toml"), "theme = \"mine\"\n").unwrap();
        let p = paths(&entries(t.path(), SyncThemes::Current));
        assert_eq!(
            p,
            vec![
                "helix/config.toml",
                "helix/languages.toml",
                "helix/themes/base.toml",
                "helix/themes/mine.toml"
            ]
        );
    }

    #[test]
    fn builtin_theme_copies_no_theme_files() {
        let t = helix_dir();
        std::fs::write(t.path().join("config.toml"), "theme = \"dark_plus\"\n").unwrap();
        let p = paths(&entries(t.path(), SyncThemes::Current));
        assert_eq!(p, vec!["helix/config.toml", "helix/languages.toml"]);
    }

    #[test]
    fn inherits_cycles_terminate_and_bad_names_ignored() {
        let t = helix_dir();
        let names = theme_closure(
            &t.path().join("themes"),
            &["loop_a".into(), "../etc".into()],
        );
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            vec!["loop_a", "loop_b"]
        );
    }

    #[test]
    fn all_themes_mode() {
        let t = helix_dir();
        let p = paths(&entries(t.path(), SyncThemes::All));
        assert_eq!(
            p.iter().filter(|p| p.starts_with("helix/themes/")).count(),
            5
        );
        assert!(!p.contains(&"helix/config.toml".to_string()));
    }
}
