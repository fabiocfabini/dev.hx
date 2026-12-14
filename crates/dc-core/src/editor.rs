//! The container editor: an image with the pinned Steel Helix and plugins,
//! copied into a named volume that every dev container mounts read-only,
//! plus the per-user setup on each entry.
//!
//! The volume keeps each editor version in a directory named by its stamp,
//! so a new plugin version is added to the volume while containers keep
//! their mount. On each entry the host links `/opt/hx-steel` in the
//! container to its own version, and every path below goes through that
//! link: the editor is built at /opt/hx-steel, and it stays there.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use crate::engine::{exec_args, put_files, Container, Ctx, UpOptions};
use crate::errors::context;
use crate::util::{fnv, hex16, Entry, SyncThemes};

/// Where the editor is in a container: a link into VOLUME_TARGET.
pub const PREFIX: &str = "/opt/hx-steel";

/// The editor volume, and where dev containers mount it.
pub const VOLUME: &str = "devcontainer-hx-editor";
pub const VOLUME_TARGET: &str = "/opt/dev.hx-editor";

/// Editor versions kept in the volume besides the current one, for
/// containers still running an older editor.
const KEEP_OLD: usize = 2;

macro_rules! repo_file {
    ($p:literal) => {
        (
            $p,
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../", $p)).as_slice(),
        )
    };
}

/// The Steel Helix fork and Steel revisions the container editor is built
/// from. STEEL_REV must match the steel-core rev in crates/dc-native/Cargo.toml
/// (and the one the host Helix was built with): Steel dylibs are tied to it.
const PINS: &[(&str, &str)] = &[
    ("HELIX_REPO", "https://github.com/mattwparas/helix.git"),
    ("HELIX_REV", "6be323a8a3f018a13a7809bd922bb21bc0dcb297"),
    ("STEEL_REPO", "https://github.com/mattwparas/steel.git"),
    ("STEEL_REV", "b4c8eb61d75926527ef56a15d61ef09cc7a1bbc2"),
];
const DOCKERFILE: &str = include_str!("../assets/editor.Dockerfile");

/// Tree-sitter grammars built into the editor (grammar names from Helix's
/// languages.toml, which can differ from language names).
pub const DEFAULT_GRAMMARS: &[&str] = &[
    "bash",
    "c",
    "capnp",
    "cmake",
    "comment",
    "cpp",
    "css",
    "csv",
    "cython",
    "devicetree",
    "diff",
    "dockerfile",
    "fortran",
    "gas",
    "git-config",
    "git-rebase",
    "gitattributes",
    "gitcommit",
    "gitignore",
    "glsl",
    "go",
    "hosts",
    "html",
    "ini",
    "jinja2",
    "json",
    "json5",
    "just",
    "kconfig",
    "llvm",
    "llvm-mir",
    "make",
    "markdown",
    "markdown_inline",
    "meson",
    "nasm",
    "properties",
    "proto",
    "python",
    "regex",
    "requirements",
    "rst",
    "rust",
    "scheme",
    "sql",
    "strace",
    "toml",
    "xml",
    "yaml",
];

/// Grammars to build besides DEFAULT_GRAMMARS (`#:container-grammars`).
static EXTRA_GRAMMARS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Set the extra grammars; changing them builds a new editor version.
pub fn set_extra_grammars(names: Vec<String>) {
    *EXTRA_GRAMMARS.lock().unwrap() = names;
}

/// DEFAULT_GRAMMARS plus the extra ones, sorted and without repeats.
pub fn grammars() -> Vec<String> {
    with_defaults(&EXTRA_GRAMMARS.lock().unwrap())
}

fn with_defaults(extra: &[String]) -> Vec<String> {
    let mut all: Vec<String> = DEFAULT_GRAMMARS.iter().map(|g| g.to_string()).collect();
    all.extend(extra.iter().cloned());
    all.sort();
    all.dedup();
    all
}

fn check_grammars(names: &[String]) -> Result<(), String> {
    let valid = |g: &String| {
        !g.is_empty()
            && g.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };
    match names.iter().find(|g| !valid(g)) {
        Some(g) => Err(format!(
            "\"{g}\" in #:container-grammars isn't a grammar name (letters, digits, - and _)."
        )),
        None => Ok(()),
    }
}

/// The plugin's own files, as they are copied into the image build context
/// (under `plugin/`): the Steel sources and the crates forge builds.
const PLUGIN_FILES: &[(&str, &[u8])] = &[
    repo_file!("cog.scm"),
    repo_file!("devcontainer.scm"),
    repo_file!("ui.scm"),
    repo_file!("native.scm"),
    repo_file!("Cargo.lock"),
    repo_file!("crates/dc-core/Cargo.toml"),
    repo_file!("crates/dc-core/assets/editor.Dockerfile"),
    repo_file!("crates/dc-core/src/lib.rs"),
    repo_file!("crates/dc-core/src/relay.rs"),
    repo_file!("crates/dc-core/src/bin/dc-relay.rs"),
    repo_file!("crates/dc-core/src/git.rs"),
    repo_file!("crates/dc-core/src/bin/dc-git-credential.rs"),
    repo_file!("crates/dc-core/src/discovery.rs"),
    repo_file!("crates/dc-core/src/editor.rs"),
    repo_file!("crates/dc-core/src/engine.rs"),
    repo_file!("crates/dc-core/src/errors.rs"),
    repo_file!("crates/dc-core/src/jsonc.rs"),
    repo_file!("crates/dc-core/src/paths.rs"),
    repo_file!("crates/dc-core/src/spec.rs"),
    repo_file!("crates/dc-core/src/sync.rs"),
    repo_file!("crates/dc-core/src/trust.rs"),
    repo_file!("crates/dc-core/src/util.rs"),
    repo_file!("crates/dc-native/Cargo.toml"),
    repo_file!("crates/dc-native/src/lib.rs"),
    repo_file!("crates/dc-native/src/engine_ffi.rs"),
];

/// Workspace manifest for the build context (only the plugin's crates).
const CONTEXT_WORKSPACE: &str = "[workspace]\nmembers = [\"crates/dc-core\", \"crates/dc-native\"]\nresolver = \"2\"\n\n[profile.release]\nstrip = true\n";

/// The pinned revisions, by name.
pub fn pins() -> BTreeMap<String, String> {
    PINS.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Identifies one editor build: pins + grammars + Dockerfile + plugin sources.
pub fn stamp() -> String {
    stamp_for(&grammars())
}

fn stamp_for(grammars: &[String]) -> String {
    let pins: String = PINS.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    let grammars = grammars.join(" ");
    let mut parts: Vec<&[u8]> = vec![pins.as_bytes(), grammars.as_bytes(), DOCKERFILE.as_bytes()];
    for (path, data) in PLUGIN_FILES {
        parts.push(path.as_bytes());
        parts.push(data);
    }
    hex16(fnv(&parts))[..12].to_string()
}

pub fn image_tag() -> String {
    format!("devcontainer-hx-editor:{}", stamp())
}

pub fn volume_name() -> String {
    VOLUME.to_string()
}

/// `--mount` value for dev containers.
pub fn volume_mount() -> String {
    format!("type=volume,source={VOLUME},target={VOLUME_TARGET},readonly")
}

/// Options for bringing up a dev container with the editor in it.
pub fn with_editor(opts: UpOptions) -> UpOptions {
    UpOptions {
        extra_mounts: vec![volume_mount()],
        root_setup: Some(link_script(&stamp())),
        ..opts
    }
}

/// Run as root in the container: point PREFIX at editor version `stamp`.
pub fn link_script(stamp: &str) -> String {
    format!(
        r#"v={VOLUME_TARGET}/{stamp}
test -x "$v/bin/hx" || {{ echo "error: the editor volume has no $v" >&2; exit 1; }}
if [ -e {PREFIX} ] && [ ! -L {PREFIX} ]; then
  echo "error: {PREFIX} already exists in the container" >&2; exit 1
fi
mkdir -p /opt && ln -sfn "$v" {PREFIX}"#
    )
}

/// Run in the editor image with the volume at /vol: add this version if it
/// isn't there yet (copied aside, then renamed into place, so a version
/// directory is always complete), and drop old versions but KEEP_OLD.
fn install_script(stamp: &str) -> String {
    install_script_in(stamp, PREFIX, "/vol")
}

fn install_script_in(stamp: &str, src: &str, vol: &str) -> String {
    format!(
        r#"set -e
cd '{vol}'
[ -f {stamp}/.stamp ] || rm -rf {stamp}
if [ ! -d {stamp} ]; then
  t=.tmp-{stamp}-$$
  rm -rf "$t"
  cp -a '{src}' "$t"
  mv -T "$t" {stamp} 2>/dev/null || rm -rf "$t"
  touch {stamp}
fi
test -x {stamp}/bin/hx
ls -1dt -- */ | sed 's#/$##' | grep -E '^[0-9a-f]{{12}}$' | grep -vx {stamp} \
  | tail -n +{keep} | xargs -r rm -rf --
find . -maxdepth 1 -name '.tmp-*' -mmin +60 -exec rm -rf {{}} +"#,
        keep = KEEP_OLD + 1
    )
}

/// The `docker build` context: Dockerfile + plugin/…
pub fn build_context() -> std::io::Result<Vec<u8>> {
    let mut entries = vec![
        Entry::text("Dockerfile", DOCKERFILE, 0o644),
        Entry::text("plugin/Cargo.toml", CONTEXT_WORKSPACE, 0o644),
    ];
    for (path, data) in PLUGIN_FILES {
        entries.push(Entry {
            path: format!("plugin/{path}"),
            data: data.to_vec(),
            mode: 0o644,
        });
    }
    crate::util::tar(&entries)
}

/// cargo jobs for the build: about one per 3 GiB of the daemon's memory.
fn jobs(ctx: &Ctx) -> usize {
    let mem: u64 = std::process::Command::new(&ctx.docker)
        .args(["info", "--format", "{{.MemTotal}}"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .unwrap_or(4 << 30);
    ((mem / (3 << 30)) as usize).clamp(1, 8)
}

fn docker_ok(ctx: &Ctx, args: &[&str]) -> bool {
    std::process::Command::new(&ctx.docker)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Make sure the editor volume exists and is filled; build the image first
/// if needed (the slow part: once per machine and plugin version).
pub fn ensure(ctx: &Ctx) -> Result<String, String> {
    let grammars = grammars();
    check_grammars(&grammars)?;
    let stamp = stamp_for(&grammars);
    let tag = image_tag();
    let check = format!("test -f /vol/{stamp}/.stamp && test -x /vol/{stamp}/bin/hx");
    let vol = |mode: &str| format!("type=volume,source={VOLUME},target=/vol{mode}");
    if docker_ok(
        ctx,
        &[
            "run",
            "--rm",
            "--mount",
            &vol(",readonly"),
            "--entrypoint",
            "/bin/sh",
            &tag,
            "-c",
            &check,
        ],
    ) {
        prune_outdated(ctx);
        return Ok(VOLUME.to_string());
    }
    if !docker_ok(ctx, &["image", "inspect", &tag]) {
        (ctx.step)("building-editor");
        let p = pins();
        let mut cmd = std::process::Command::new(&ctx.docker);
        cmd.args(["build", "-t", &tag]);
        for (key, value) in &p {
            cmd.arg("--build-arg").arg(format!("{key}={value}"));
        }
        cmd.arg("--build-arg").arg(format!("JOBS={}", jobs(ctx)));
        cmd.arg("--build-arg").arg(format!("STAMP={stamp}"));
        cmd.arg("--build-arg")
            .arg(format!("GRAMMARS={}", grammars.join(" ")));
        cmd.arg("-");
        let build_ctx = build_context().map_err(|e| e.to_string())?;
        ctx.run_logged(&mut cmd, Some(&build_ctx))
            .map_err(|e| context("Building the editor (Helix for the container)", e))?;
    }
    (ctx.step)("installing-editor");
    ctx.run_logged(
        std::process::Command::new(&ctx.docker).args([
            "run",
            "--rm",
            "--mount",
            &vol(""),
            "--entrypoint",
            "/bin/sh",
            &tag,
            "-c",
            &install_script(&stamp),
        ]),
        None,
    )
    .map_err(|e| context("Installing the editor into its Docker volume", e))?;
    prune_outdated(ctx);
    Ok(VOLUME.to_string())
}

/// Remove editor images of other stamps, and the per-version volumes of
/// earlier plugin versions. Such a volume still mounted by some container
/// can't be removed; it goes once that container is recreated (the engine
/// recreates containers that lack the editor volume).
fn prune_outdated(ctx: &Ctx) {
    let list = |args: &[&str]| -> Vec<String> {
        std::process::Command::new(&ctx.docker)
            .args(args)
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let quiet = |args: &[&str]| {
        let _ = std::process::Command::new(&ctx.docker)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    };
    let current = stamp();
    let volumes = list(&[
        "volume",
        "ls",
        "-q",
        "--filter",
        "name=devcontainer-hx-editor-",
    ]);
    for v in outdated(&volumes, "devcontainer-hx-editor-", &current) {
        quiet(&["volume", "rm", &v]);
    }
    let tags = list(&[
        "image",
        "ls",
        "devcontainer-hx-editor",
        "--format",
        "{{.Tag}}",
    ]);
    for t in outdated(&tags, "", &current) {
        quiet(&["image", "rm", &format!("devcontainer-hx-editor:{t}")]);
    }
}

/// Names `prefix<stamp>` (12 hex digits) whose stamp isn't `current`.
fn outdated(names: &[String], prefix: &str, current: &str) -> Vec<String> {
    names
        .iter()
        .filter(|n| {
            n.strip_prefix(prefix).is_some_and(|s| {
                s.len() == 12 && s.chars().all(|c| c.is_ascii_hexdigit()) && s != current
            })
        })
        .cloned()
        .collect()
}

/// The managed init.scm/helix.scm for container users.
/// ddt is required here, not only by devcontainer.scm: Helix registers the
/// typed commands (`:ddt-toggle`, ...) of modules init.scm requires itself.
const INIT_SCM: &str = ";; managed-by: devcontainer.hx (rewritten on every entry)\n(require \"ddt/ddt.scm\")\n(require \"devcontainer-hx/devcontainer.scm\")\n(devcontainer-keymap-from-env!)\n";
const HELIX_SCM: &str = ";; managed-by: devcontainer.hx\n";

/// What to mirror from the host on entry.
pub struct HostMirror<'a> {
    /// Host Helix config dir (`config.toml`, `languages.toml`, themes, `init.scm`).
    pub helix_dir: &'a Path,
    /// Host Steel cogs dir; `None` mirrors no plugins.
    pub cogs_dir: Option<&'a Path>,
    /// Cog names never to mirror.
    pub exclude: &'a [String],
    pub themes: SyncThemes,
}

/// The container's init.scm: the plugin first (so it loads even if the host
/// part fails), then the host's init.scm with unavailable requires disabled.
pub fn container_init_scm(host_init: Option<&str>, unavailable: &[String]) -> String {
    let mut s = INIT_SCM.to_string();
    if let Some(h) = host_init {
        s.push_str("\n;; ---- mirrored from the host's init.scm ----\n");
        s.push_str(&crate::sync::container_init(h, unavailable));
        s.push('\n');
    }
    s
}

/// Per-entry setup as the remote user: a writable Steel home linking the
/// volume's plugins, the host's pure-Scheme plugins and Steel config, and the
/// mirrored host Helix config.
pub fn setup_user(ctx: &Ctx, c: &Container, host: Option<&HostMirror>) -> Result<(), String> {
    (ctx.step)("syncing-config");
    let script = format!(
        r#"s="${{XDG_DATA_HOME:-$HOME/.local/share}}/steel"
mkdir -p "$s/cogs" || exit 1
for d in "$s/cogs"/*; do [ -L "$d" ] || rm -rf "$d"; done
for c in {PREFIX}/steel/cogs/*; do
  n=${{c##*/}}; [ "$n" = helix ] && continue
  [ -L "$s/cogs/$n" ] || rm -rf "$s/cogs/$n"; ln -sfn "$c" "$s/cogs/$n"
done
[ -L "$s/native" ] || rm -rf "$s/native"; ln -sfn {PREFIX}/steel/native "$s/native"
rm -rf "$s/cached-modules"
mkdir -p "$HOME/.config/helix""#
    );
    crate::engine::exec_capture(ctx, c, &["/bin/sh".into(), "-c".into(), script])
        .map_err(|e| context("Setting up the editor in the container", e))?;
    let Some(host) = host else {
        return put_files(
            ctx,
            c,
            "$HOME/.config",
            &[
                Entry::text("helix/init.scm", INIT_SCM, 0o644),
                Entry::text("helix/helix.scm", HELIX_SCM, 0o644),
            ],
        );
    };
    let read = |f: &str| std::fs::read_to_string(host.helix_dir.join(f)).ok();
    let unavailable = host
        .cogs_dir
        .map(|d| crate::sync::unavailable_cogs(d, host.exclude))
        .unwrap_or_default();
    let init = container_init_scm(read("init.scm").as_deref(), &unavailable);
    let helix_scm = match read("helix.scm") {
        Some(h) => format!("{HELIX_SCM}{h}"),
        None => HELIX_SCM.to_string(),
    };
    let mut entries = vec![
        Entry::text("helix/init.scm", &init, 0o644),
        Entry::text("helix/helix.scm", &helix_scm, 0o644),
    ];
    entries.extend(crate::sync::entries(host.helix_dir, host.themes));
    put_files(ctx, c, "$HOME/.config", &entries)?;
    if let Some(dir) = host.cogs_dir {
        let cogs = crate::sync::cog_entries(dir, host.exclude);
        if !cogs.is_empty() {
            put_files(
                ctx,
                c,
                "${XDG_DATA_HOME:-$HOME/.local/share}/steel/cogs",
                &cogs,
            )?;
        }
    }
    Ok(())
}

/// Environment for the container editor and shells.
pub fn session_env(c: &Container, host_workspace: &Path) -> BTreeMap<String, String> {
    let path =
        c.env.get("PATH").cloned().unwrap_or_else(|| {
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into()
        });
    BTreeMap::from([
        ("PATH".into(), format!("{PREFIX}/bin:{path}")),
        ("HELIX_RUNTIME".into(), format!("{PREFIX}/runtime")),
        ("COLORTERM".into(), "truecolor".into()),
        ("TERM".into(), "xterm-256color".into()),
        ("HX_DEVCONTAINER".into(), "1".into()),
        (
            "HX_DEVCONTAINER_WORKSPACE".into(),
            c.workspace_folder.clone(),
        ),
        (
            "HX_DEVCONTAINER_HOST_WORKSPACE".into(),
            host_workspace.display().to_string(),
        ),
    ])
}

/// Full argv (starting with the docker binary) to run the container editor
/// on `files` (container paths) in a terminal. `keymap` is the prefix key of
/// the optional keymap the host uses; the container editor binds the same.
pub fn editor_argv(
    docker: &str,
    c: &Container,
    host_workspace: &Path,
    files: &[String],
    keymap: Option<&str>,
) -> Vec<String> {
    let mut argv = vec![docker.to_string(), "exec".into()];
    let mut hx = vec![format!("{PREFIX}/bin/hx")];
    hx.extend(files.iter().cloned());
    let mut env = session_env(c, host_workspace);
    if let Some(k) = keymap {
        env.insert("HX_DEVCONTAINER_KEYMAP".into(), k.into());
    }
    argv.extend(exec_args(c, true, &env, &hx));
    argv
}

/// Full argv for an interactive shell in the container. Not a login shell:
/// the session env already holds the probed login env (with the image's PATH
/// entries merged back), and /etc/profile would reset PATH again.
pub fn shell_argv(docker: &str, c: &Container, host_workspace: &Path) -> Vec<String> {
    let mut argv = vec![docker.to_string(), "exec".into()];
    let sh = "s=$(getent passwd \"$(id -un)\" 2>/dev/null | cut -d: -f7); [ -x \"$s\" ] || s=/bin/sh; exec \"$s\" -i";
    argv.extend(exec_args(
        c,
        true,
        &session_env(c, host_workspace),
        &["/bin/sh".into(), "-c".into(), sh.into()],
    ));
    argv
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every plugin source must be in the image build context, or the image
    /// ships without the native library (forge doesn't fail on a broken dylib).
    #[test]
    fn build_context_has_every_plugin_source() {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut want = Vec::new();
        for dir in [
            "",
            "crates/dc-core/src",
            "crates/dc-core/src/bin",
            "crates/dc-native/src",
        ] {
            for e in std::fs::read_dir(repo.join(dir)).unwrap() {
                let name = e.unwrap().file_name().into_string().unwrap();
                let ext = if dir.is_empty() { ".scm" } else { ".rs" };
                if name.ends_with(ext) {
                    want.push(if dir.is_empty() {
                        name
                    } else {
                        format!("{dir}/{name}")
                    });
                }
            }
        }
        let have: Vec<&str> = PLUGIN_FILES.iter().map(|(p, _)| *p).collect();
        for w in &want {
            assert!(have.contains(&w.as_str()), "{w} missing from PLUGIN_FILES");
        }
    }

    /// The install script adds a version once and keeps KEEP_OLD older ones.
    #[test]
    fn install_adds_the_version_and_drops_old_ones() {
        let dir = tempfile::tempdir().unwrap();
        let (src, vol) = (dir.path().join("src"), dir.path().join("vol"));
        let sh = |script: &str| {
            let o = std::process::Command::new("/bin/sh")
                .args(["-c", script])
                .output()
                .unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        sh(&format!(
            "mkdir -p {s}/bin && touch {s}/.stamp && printf '#!/bin/sh\n' > {s}/bin/hx && chmod +x {s}/bin/hx",
            s = src.display()
        ));
        // Four older versions (oldest first), a half-copied one, a stale
        // temporary copy and something that isn't ours.
        let old = [
            "000000000001",
            "000000000002",
            "000000000003",
            "000000000004",
        ];
        for (i, v) in old.iter().enumerate() {
            sh(&format!(
                "mkdir -p {d}/{v} && touch -d '2026-01-0{} 00:00' {d}/{v}",
                i + 1,
                d = vol.display()
            ));
        }
        sh(&format!(
            "mkdir -p {d}/abcdefabcdef {d}/.tmp-x {d}/mine && touch -d '2026-01-01' {d}/.tmp-x",
            d = vol.display()
        ));
        let script = install_script_in(
            "abcdefabcdef",
            &src.display().to_string(),
            &vol.display().to_string(),
        );
        sh(&script);
        let mut have: Vec<String> = std::fs::read_dir(&vol)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        have.sort();
        assert_eq!(
            have,
            ["000000000003", "000000000004", "abcdefabcdef", "mine"]
        );
        assert!(vol.join("abcdefabcdef/bin/hx").exists());
        // Again: nothing to do, nothing changes.
        sh(&script);
        assert_eq!(std::fs::read_dir(&vol).unwrap().count(), 4);
    }

    #[test]
    fn outdated_keeps_current_and_foreign_names() {
        let names: Vec<String> = [
            "devcontainer-hx-editor-37a8a6a1e9e1",
            "devcontainer-hx-editor-7f482fad10d4",
            "devcontainer-hx-6be323a8a3f0",
            "devcontainer-hx-editor-mine",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            outdated(&names, "devcontainer-hx-editor-", "7f482fad10d4"),
            vec!["devcontainer-hx-editor-37a8a6a1e9e1".to_string()]
        );
    }

    #[test]
    fn container_init_loads_the_plugin_before_the_host_config() {
        assert_eq!(container_init_scm(None, &[]), INIT_SCM);
        let s = container_init_scm(Some("(require \"x/x.scm\")\n(foo)"), &["x".into()]);
        assert!(s.starts_with(INIT_SCM));
        assert!(s.contains(";; not available in the container: (require \"x/x.scm\")"));
        assert!(s.ends_with("(foo)\n"));
    }

    #[test]
    fn steel_pin_matches_the_native_library() {
        let manifest = include_str!("../../dc-native/Cargo.toml");
        assert!(
            manifest.contains(&pins()["STEEL_REV"][..]),
            "STEEL_REV must equal the steel-core rev in crates/dc-native/Cargo.toml"
        );
    }

    #[test]
    fn extra_grammars_join_the_defaults_and_change_the_stamp() {
        let names = |v: &[&str]| v.iter().map(|g| g.to_string()).collect::<Vec<_>>();
        let defaults = with_defaults(&[]);
        assert!(defaults.contains(&"cpp".to_string()));
        assert!(defaults.contains(&"gitcommit".to_string()));
        assert_eq!(with_defaults(&names(&["cpp", "rust"])), defaults);
        let more = with_defaults(&names(&["zig", "elixir"]));
        assert_eq!(more.len(), defaults.len() + 2);
        assert!(more.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(stamp_for(&defaults), stamp_for(&defaults));
        assert_ne!(stamp_for(&defaults), stamp_for(&more));
        assert_eq!(
            stamp_for(&with_defaults(&names(&["zig", "elixir"]))),
            stamp_for(&with_defaults(&names(&["elixir", "zig", "zig"])))
        );
        assert!(check_grammars(&more).is_ok());
        assert!(check_grammars(&names(&["c-sharp", "markdown_inline"])).is_ok());
        for bad in ["zig\"]", "a b", "", "x;rm"] {
            let err = check_grammars(&names(&["rust", bad])).unwrap_err();
            assert!(err.contains("#:container-grammars"), "{err}");
        }
    }

    #[test]
    fn pins_and_stamp() {
        let p = pins();
        assert!(p["HELIX_REV"].len() == 40 && p["STEEL_REV"].len() == 40);
        assert_eq!(stamp(), stamp());
        assert_eq!(stamp().len(), 12);
        assert_eq!(
            volume_mount(),
            "type=volume,source=devcontainer-hx-editor,target=/opt/dev.hx-editor,readonly"
        );
    }

    #[test]
    fn build_context_has_dockerfile_and_plugin() {
        let tar = build_context().unwrap();
        let mut ar = tar::Archive::new(tar.as_slice());
        let names: Vec<String> = ar
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().display().to_string())
            .collect();
        for want in [
            "Dockerfile",
            "plugin/Cargo.toml",
            "plugin/cog.scm",
            "plugin/crates/dc-native/src/lib.rs",
        ] {
            assert!(
                names.iter().any(|n| n == want),
                "{want} missing from {names:?}"
            );
        }
    }

    #[test]
    fn editor_argv_runs_hx_with_session_env() {
        let c = Container {
            id: "cid".into(),
            remote_user: "dev".into(),
            workspace_folder: "/workspaces/p".into(),
            env: BTreeMap::from([("PATH".into(), "/usr/bin".into())]),
            created: false,
            config_changed: false,
            ssh_agent: false,
            git_credentials: false,
        };
        let a = editor_argv(
            "docker",
            &c,
            Path::new("/home/me/p"),
            &["app/main.py:3".into()],
            Some("x"),
        );
        assert_eq!(&a[..4], ["docker", "exec", "-i", "-t"]);
        assert!(a.contains(&"HX_DEVCONTAINER_KEYMAP=x".to_string()));
        assert!(a.contains(&"PATH=/opt/hx-steel/bin:/usr/bin".to_string()));
        assert!(a.contains(&"HX_DEVCONTAINER=1".to_string()));
        assert_eq!(
            &a[a.len() - 3..],
            ["cid", "/opt/hx-steel/bin/hx", "app/main.py:3"]
        );
    }
}
