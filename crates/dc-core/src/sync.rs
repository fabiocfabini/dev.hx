//! Which host Helix config files and Steel plugins to mirror into the container.
//!
//! Always `config.toml` and `languages.toml` (when present). Themes: by default
//! only the theme(s) `config.toml` selects, plus their `inherits` chain, and
//! only when they are user themes in `themes/`; built-in themes need nothing.
//!
//! Plugins: every pure-Scheme cog in the host Steel home, except the ones the
//! container editor already has from its volume and the ones the user excludes.
//! Cogs with native libraries are skipped: they were built for the host.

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

/// Cogs the container editor gets from its own volume (or that the fork
/// writes itself at start); the host copies of these are never mirrored.
pub const VOLUME_COGS: &[&str] = &["helix", "devcontainer-hx", "notify", "ddt"];

/// Largest single file copied from a host cog.
const MAX_COG_FILE: u64 = 4 << 20;

/// Host Steel cogs dir: `$STEEL_HOME/cogs`, else `$XDG_DATA_HOME/steel/cogs`,
/// else `~/.local/share/steel/cogs`.
pub fn host_cogs_dir() -> PathBuf {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    env("STEEL_HOME")
        .or_else(|| env("XDG_DATA_HOME").map(|d| d.join("steel")))
        .unwrap_or_else(|| {
            env("HOME")
                .unwrap_or_else(|| "/".into())
                .join(".local/share/steel")
        })
        .join("cogs")
}

/// Whether a cog declares native libraries in its `cog.scm`.
fn has_native_code(cog: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(cog.join("cog.scm")) else {
        return false;
    };
    text.lines().any(|l| {
        let l = l.trim_start();
        l.starts_with("(define dylibs") && !l.contains("'()")
    })
}

/// Host cogs that the container editor can load and the user wants.
pub fn mirrored_cogs(cogs_dir: &Path, exclude: &[String]) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(cogs_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|n| !n.starts_with('.'))
        .filter(|n| !VOLUME_COGS.contains(&n.as_str()) && !exclude.iter().any(|x| x == n))
        .filter(|n| !has_native_code(&cogs_dir.join(n)))
        .collect();
    names.sort();
    names
}

/// Host cogs the container editor will not have: excluded, or native code.
pub fn unavailable_cogs(cogs_dir: &Path, exclude: &[String]) -> Vec<String> {
    let mirrored = mirrored_cogs(cogs_dir, exclude);
    let Ok(rd) = std::fs::read_dir(cogs_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|n| !n.starts_with('.'))
        .filter(|n| !VOLUME_COGS.contains(&n.as_str()) && !mirrored.contains(n))
        .collect();
    names.sort();
    names
}

fn collect_files(dir: &Path, rel: &str, out: &mut Vec<Entry>) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.filter_map(|e| e.ok()) {
        let Some(name) = e.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with('.') {
            continue; // .git, .github, .assets: not needed to run
        }
        let Ok(meta) = std::fs::symlink_metadata(e.path()) else {
            continue;
        };
        let path = format!("{rel}/{name}");
        if meta.is_dir() {
            collect_files(&e.path(), &path, out);
        } else if meta.is_file() && meta.len() <= MAX_COG_FILE {
            if let Ok(data) = std::fs::read(e.path()) {
                out.push(Entry {
                    path,
                    data,
                    mode: meta.permissions().mode() & 0o755,
                });
            }
        }
    }
}

/// Files of the mirrored cogs, as payload entries relative to the cogs dir.
pub fn cog_entries(cogs_dir: &Path, exclude: &[String]) -> Vec<Entry> {
    let mut out = Vec::new();
    for name in mirrored_cogs(cogs_dir, exclude) {
        collect_files(&cogs_dir.join(&name), &name, &mut out);
    }
    out
}

/// The host's init.scm for the container: requires of cogs the container
/// editor will not have are commented out, so the rest still loads.
pub fn container_init(host_init: &str, unavailable: &[String]) -> String {
    host_init
        .lines()
        .map(|l| {
            let t = l.trim_start();
            let skip = t.starts_with("(require") && {
                let target = t.split('"').nth(1).unwrap_or("");
                let first = target.split('/').next().unwrap_or("");
                unavailable.iter().any(|u| u == first)
            };
            if skip {
                format!(";; not available in the container: {l}")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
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

    fn cogs_dir() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        for (f, body) in [
            ("forest/cog.scm", "(define package-name 'forest)\n"),
            ("forest/forest.scm", "(provide x)\n"),
            ("forest/.git/HEAD", "ref\n"),
            ("forest/.github/assets/big.gif", "gif"),
            ("forest/ui/tree.scm", ";; tree\n"),
            ("xit/cog.scm", "(define dylibs '())\n"),
            ("xit/xit.scm", ""),
            ("native-one/cog.scm", "(define dylibs '((#:name \"n\")))\n"),
            ("notify/notify.scm", ""),
            ("helix/keymaps.scm", ""),
            ("devcontainer-hx/cog.scm", ""),
        ] {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        t
    }

    #[test]
    fn mirrors_pure_scheme_cogs_only() {
        let t = cogs_dir();
        assert_eq!(mirrored_cogs(t.path(), &[]), vec!["forest", "xit"]);
        assert_eq!(mirrored_cogs(t.path(), &["xit".into()]), vec!["forest"]);
        assert_eq!(
            unavailable_cogs(t.path(), &["xit".into()]),
            vec!["native-one", "xit"]
        );
        let mut p = paths(&cog_entries(t.path(), &[]));
        p.sort();
        assert_eq!(
            p,
            vec![
                "forest/cog.scm",
                "forest/forest.scm",
                "forest/ui/tree.scm",
                "xit/cog.scm",
                "xit/xit.scm"
            ]
        );
    }

    #[test]
    fn init_comments_out_unavailable_requires() {
        let host = "(require \"helix/keymaps.scm\")\n  (require \"xit/xit.scm\")\n(require \"forest/forest.scm\")";
        let out = container_init(host, &["xit".into()]);
        assert_eq!(
            out,
            "(require \"helix/keymaps.scm\")\n;; not available in the container:   (require \"xit/xit.scm\")\n(require \"forest/forest.scm\")"
        );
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
