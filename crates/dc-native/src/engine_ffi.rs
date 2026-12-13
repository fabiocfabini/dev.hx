//! Container operations for the plugin: discovery, trust, state, and a
//! background start job that Scheme polls (step / done / error).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use dc_core::engine::{self, Container, Ctx, UpOptions};
use dc_core::util::SyncThemes;
use steel::rvals::Custom;

/// Prefix key of the optional keymap (`devcontainer-keymap!`), handed to the
/// container editor so it binds the same keys.
static KEYMAP: Mutex<Option<String>> = Mutex::new(None);

static MIRROR_EXCLUDE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Forward the host's SSH agent into containers (`#:ssh-agent`).
static SSH_AGENT: AtomicBool = AtomicBool::new(true);

/// `(dc-set-ssh-agent! #t)`
pub fn set_ssh_agent(on: bool) {
    SSH_AGENT.store(on, Ordering::Relaxed);
}

/// Answer the container's git credential requests (`#:git-credentials`).
static GIT_CREDENTIALS: AtomicBool = AtomicBool::new(true);

/// `(dc-set-git-credentials! #t)`
pub fn set_git_credentials(on: bool) {
    GIT_CREDENTIALS.store(on, Ordering::Relaxed);
}

/// `(dc-set-container-exclude! "a,b")`: host plugins not to mirror.
pub fn set_container_exclude(names: String) {
    *MIRROR_EXCLUDE.lock().unwrap() = names
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect();
}

/// `(dc-set-container-grammars! "zig,elixir")`: grammars to build into the
/// container editor besides the default ones.
pub fn set_container_grammars(names: String) {
    dc_core::editor::set_extra_grammars(
        names
            .split(',')
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .collect(),
    );
}

/// `(dc-set-keymap-prefix! "x")`
pub fn set_keymap_prefix(prefix: String) {
    *KEYMAP.lock().unwrap() = Some(prefix);
}

pub fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
                .join(".local/state")
        })
        .join("devcontainer.hx")
}

pub fn log_path(root: &str) -> String {
    state_dir()
        .join("logs")
        .join(format!(
            "{}.log",
            dc_core::util::workspace_id(Path::new(root))
        ))
        .display()
        .to_string()
}

fn docker() -> PathBuf {
    std::env::var_os("DOCKER")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| "docker".into())
}

fn host_ids() -> Option<(u32, u32)> {
    let id = |flag: &str| -> Option<u32> {
        let o = std::process::Command::new("id").arg(flag).output().ok()?;
        String::from_utf8_lossy(&o.stdout).trim().parse().ok()
    };
    Some((id("-u")?, id("-g")?))
}

fn spec_for(root: &str) -> Result<dc_core::spec::Spec, String> {
    let root = Path::new(root);
    let cfg =
        dc_core::discovery::config_in(root).ok_or("no devcontainer.json in this workspace")?;
    dc_core::spec::load(root, &cfg, &|k| std::env::var(k).ok())
}

pub fn find_root(cwd: String) -> Option<String> {
    dc_core::discovery::find_root(Path::new(&cwd)).map(|p| p.display().to_string())
}

pub fn config_file(root: String) -> Option<String> {
    dc_core::discovery::config_in(Path::new(&root)).map(|p| p.display().to_string())
}

pub fn trusted(root: String) -> bool {
    dc_core::trust::TrustStore::new(&state_dir()).is_trusted(Path::new(&root))
}

pub fn trust(root: String) -> bool {
    dc_core::trust::TrustStore::new(&state_dir())
        .add(Path::new(&root))
        .is_ok()
}

/// "absent" | "running" | "stopped", with "-changed" when the config
/// changed since the container was created; "error: …" on failure.
pub fn container_state(root: String) -> String {
    let spec = match spec_for(&root) {
        Ok(s) => s,
        Err(e) => return format!("error: {e}"),
    };
    let log = PathBuf::from(log_path(&root));
    let ctx = Ctx {
        docker: docker(),
        log: &log,
        step: &|_| {},
        host_ids: None,
    };
    if let Err(e) = engine::check_docker(&ctx) {
        return format!("error: {e}");
    }
    match engine::find(&ctx, &spec) {
        Ok(None) => "absent".into(),
        Ok(Some(e)) => {
            let base = if e.running { "running" } else { "stopped" };
            let changed =
                !e.config_hash.is_empty() && e.config_hash != dc_core::spec::config_hash(&spec);
            if changed {
                format!("{base}-changed")
            } else {
                base.into()
            }
        }
        Err(e) => format!("error: {e}"),
    }
}

#[derive(Default)]
struct JobState {
    step: String,
    done: bool,
    error: Option<String>,
    container: Option<Container>,
}

#[derive(Clone)]
pub struct Job {
    root: String,
    state: Arc<Mutex<JobState>>,
}

impl Custom for Job {}

/// Start (or reuse) the container in the background. mode: "attach" |
/// "rebuild" | "no-cache".
pub fn start(root: String, mode: String) -> Job {
    let state = Arc::new(Mutex::new(JobState {
        step: "starting".into(),
        ..Default::default()
    }));
    let job = Job {
        root: root.clone(),
        state: state.clone(),
    };
    std::thread::spawn(move || {
        let st = state.clone();
        let result = run_start(&root, &mode, &move |s: &str| {
            st.lock().unwrap().step = s.to_string()
        });
        let mut s = state.lock().unwrap();
        match result {
            Ok(c) => s.container = Some(c),
            Err(e) => s.error = Some(e),
        }
        s.done = true;
    });
    job
}

fn run_start(root: &str, mode: &str, step: &(dyn Fn(&str) + Sync)) -> Result<Container, String> {
    let log = PathBuf::from(log_path(root));
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&log, format!("devcontainer.hx: {mode} {root}\n"));
    let spec = spec_for(root)?;
    let ctx = Ctx {
        docker: docker(),
        log: &log,
        step,
        host_ids: host_ids(),
    };
    engine::check_docker(&ctx)?;
    // From here on the log has the details.
    bring_up(&ctx, root, mode, &spec)
        .map_err(|e| format!("{e}\n:devcontainer-log shows the details."))
}

/// The start job's steps once Docker is known to work.
fn bring_up(
    ctx: &Ctx,
    root: &str,
    mode: &str,
    spec: &dc_core::spec::Spec,
) -> Result<Container, String> {
    let step = ctx.step;
    dc_core::editor::ensure(ctx)?;
    let opts = dc_core::editor::with_editor(UpOptions {
        rebuild: mode == "rebuild",
        no_cache: mode == "no-cache",
        ssh_agent: SSH_AGENT
            .load(Ordering::Relaxed)
            .then(dc_core::relay::host_agent)
            .flatten(),
        git_identity: dc_core::git::host_identity(Path::new(root)),
        git_credentials: GIT_CREDENTIALS.load(Ordering::Relaxed),
        ..Default::default()
    });
    let c = engine::up(ctx, spec, &opts)?;
    let helix = dc_core::sync::host_helix_dir();
    let cogs = dc_core::sync::host_cogs_dir();
    let exclude = MIRROR_EXCLUDE.lock().unwrap().clone();
    let mirror = dc_core::editor::HostMirror {
        helix_dir: &helix,
        cogs_dir: Some(&cogs),
        exclude: &exclude,
        themes: SyncThemes::Current,
    };
    dc_core::editor::setup_user(ctx, &c, Some(&mirror))?;
    engine::attach(ctx, spec, &c)?;
    step("ready");
    Ok(c)
}

impl Job {
    pub fn step(&self) -> String {
        self.state.lock().unwrap().step.clone()
    }

    pub fn is_done(&self) -> bool {
        self.state.lock().unwrap().done
    }

    pub fn error(&self) -> Option<String> {
        self.state.lock().unwrap().error.clone()
    }

    pub fn config_changed(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .container
            .as_ref()
            .is_some_and(|c| c.config_changed)
    }

    /// "forwarded" | "off" (disabled) | "unavailable" (no host agent, or the
    /// relay failed: see the log); "" before the container is up.
    pub fn ssh_agent(&self) -> String {
        let s = self.state.lock().unwrap();
        match &s.container {
            None => String::new(),
            Some(c) if c.ssh_agent => "forwarded".into(),
            Some(_) if !SSH_AGENT.load(Ordering::Relaxed) => "off".into(),
            Some(_) => "unavailable".into(),
        }
    }

    /// "<email or name>, HTTPS credentials from the host" etc.; "" before the
    /// container is up.
    pub fn git(&self) -> String {
        let s = self.state.lock().unwrap();
        let Some(c) = &s.container else {
            return String::new();
        };
        let who = c
            .env
            .get("GIT_AUTHOR_EMAIL")
            .or_else(|| c.env.get("GIT_AUTHOR_NAME"))
            .map(String::as_str)
            .unwrap_or("no identity on the host");
        let creds = if c.git_credentials {
            "HTTPS credentials from the host"
        } else if !GIT_CREDENTIALS.load(Ordering::Relaxed) {
            "credentials off"
        } else {
            "credentials unavailable (see the log)"
        };
        format!("{who}, {creds}")
    }

    /// argv for the container editor; `files` are host paths (with optional
    /// :line:col), mapped into the container.
    pub fn editor_argv(&self, files: Vec<String>) -> Vec<String> {
        let s = self.state.lock().unwrap();
        let Some(c) = &s.container else {
            return Vec::new();
        };
        let root = Path::new(&self.root);
        let mapped: Vec<String> = files
            .iter()
            .filter_map(|f| map_path(root, &c.workspace_folder, f))
            .collect();
        let keymap = KEYMAP.lock().unwrap().clone();
        dc_core::editor::editor_argv(
            &docker().display().to_string(),
            c,
            root,
            &mapped,
            keymap.as_deref(),
        )
    }

    pub fn shell_argv(&self) -> Vec<String> {
        let s = self.state.lock().unwrap();
        let Some(c) = &s.container else {
            return Vec::new();
        };
        dc_core::editor::shell_argv(&docker().display().to_string(), c, Path::new(&self.root))
    }
}

/// `/host/root/a/b.rs:3:1` → `/workspaces/root/a/b.rs:3:1`.
pub fn map_path(root: &Path, remote_root: &str, file: &str) -> Option<String> {
    let (path, suffix) = dc_core::paths::split_position(file, root);
    let rel = dc_core::paths::rel_path(root, root, Path::new(&path))?;
    Some(dc_core::paths::remote_path(remote_root, &rel) + &suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_host_paths_into_the_container() {
        let root = Path::new("/home/me/proj");
        assert_eq!(
            map_path(root, "/workspaces/proj", "/home/me/proj/app/main.py:3:1").as_deref(),
            Some("/workspaces/proj/app/main.py:3:1")
        );
        assert_eq!(map_path(root, "/workspaces/proj", "/etc/passwd"), None);
    }
}
