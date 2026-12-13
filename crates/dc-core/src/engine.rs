//! Bring a dev container up with the docker CLI: build or pull the image,
//! remap the remote user's UID, create or start the container, run the
//! lifecycle commands, and probe the user's environment.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::errors::context;
use crate::spec::{Lifecycle, Source, Spec};

pub const LABEL_FOLDER: &str = "devcontainer.local_folder";
pub const LABEL_CONFIG: &str = "devcontainer.config_file";
pub const LABEL_HASH: &str = "dev.hx.config_hash";

/// Keep-alive entrypoint used when `overrideCommand` is true (the default).
const KEEP_ALIVE: &str =
    "echo Container started\ntrap \"exit 0\" 15\nwhile sleep 1 & wait $!; do :; done";

/// Remap the remote user to the host uid/gid (adapted from the Dev Container
/// CLI's updateUID.Dockerfile, MIT).
const UID_DOCKERFILE: &str = r#"ARG BASE_IMAGE
FROM $BASE_IMAGE
USER root
ARG REMOTE_USER
ARG NEW_UID
ARG NEW_GID
SHELL ["/bin/sh", "-c"]
RUN eval $(sed -n "s/${REMOTE_USER}:[^:]*:\([^:]*\):\([^:]*\):[^:]*:\([^:]*\).*/OLD_UID=\1;OLD_GID=\2;HOME_FOLDER=\3/p" /etc/passwd); \
	eval $(sed -n "s/\([^:]*\):[^:]*:${NEW_UID}:.*/EXISTING_USER=\1/p" /etc/passwd); \
	eval $(sed -n "s/\([^:]*\):[^:]*:${NEW_GID}:.*/EXISTING_GROUP=\1/p" /etc/group); \
	if [ -z "$OLD_UID" ]; then \
		echo "Remote user not found in /etc/passwd ($REMOTE_USER)."; \
	elif [ "$OLD_UID" = "$NEW_UID" -a "$OLD_GID" = "$NEW_GID" ]; then \
		echo "UIDs and GIDs are the same ($NEW_UID:$NEW_GID)."; \
	elif [ "$OLD_UID" != "$NEW_UID" -a -n "$EXISTING_USER" ]; then \
		echo "User with UID exists ($EXISTING_USER=$NEW_UID)."; \
	else \
		if [ "$OLD_GID" != "$NEW_GID" -a -n "$EXISTING_GROUP" ]; then \
			echo "Group with GID exists ($EXISTING_GROUP=$NEW_GID)."; \
			NEW_GID="$OLD_GID"; \
		fi; \
		echo "Updating UID:GID from $OLD_UID:$OLD_GID to $NEW_UID:$NEW_GID."; \
		sed -i -e "s/\(${REMOTE_USER}:[^:]*:\)[^:]*:[^:]*/\1${NEW_UID}:${NEW_GID}/" /etc/passwd; \
		if [ "$OLD_GID" != "$NEW_GID" ]; then \
			sed -i -e "s/\([^:]*:[^:]*:\)${OLD_GID}:/\1${NEW_GID}:/" /etc/group; \
		fi; \
		chown -R $NEW_UID:$NEW_GID $HOME_FOLDER; \
	fi;
ARG IMAGE_USER
USER $IMAGE_USER
"#;

/// Where the docker CLI is and where command output goes.
pub struct Ctx<'a> {
    pub docker: PathBuf,
    pub log: &'a Path,
    pub step: &'a (dyn Fn(&str) + Sync),
    /// Host uid/gid for the UID remap (None: skip it).
    pub host_ids: Option<(u32, u32)>,
}

#[derive(Default, Clone)]
pub struct UpOptions {
    pub rebuild: bool,
    pub no_cache: bool,
    /// Extra `--mount` values (e.g. the editor volume).
    pub extra_mounts: Vec<String>,
    /// A shell script run as root on every entry, before anything else runs
    /// in the container (e.g. linking in the editor, see editor.rs).
    pub root_setup: Option<String>,
    /// Host SSH agent socket to forward into the container (see agent.rs).
    pub ssh_agent: Option<PathBuf>,
    /// Identity env for the container's git (see git.rs).
    pub git_identity: BTreeMap<String, String>,
    /// Answer the container's git credential requests with the host's git.
    pub git_credentials: bool,
}

#[derive(Debug, Clone)]
pub struct Container {
    pub id: String,
    pub remote_user: String,
    pub workspace_folder: String,
    /// remoteEnv (resolved) on top of the probed user environment.
    pub env: BTreeMap<String, String>,
    pub created: bool,
    pub config_changed: bool,
    /// The host's SSH agent is forwarded (SSH_AUTH_SOCK is set).
    pub ssh_agent: bool,
    /// Git credential requests go to the host's git.
    pub git_credentials: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Existing {
    pub id: String,
    pub running: bool,
    pub config_hash: String,
}

impl Ctx<'_> {
    fn cmd(&self) -> Command {
        Command::new(&self.docker)
    }

    fn log_line(&self, line: &str) {
        if let Ok(mut f) = File::options().create(true).append(true).open(self.log) {
            let _ = writeln!(f, "{line}");
        }
    }

    /// Why `cmd` couldn't be started.
    fn spawn_error(&self, cmd: &Command, e: std::io::Error) -> String {
        if e.kind() == std::io::ErrorKind::NotFound && cmd.get_program() == self.docker.as_os_str()
        {
            crate::errors::docker_missing()
        } else {
            format!("`{}` couldn't be started: {e}", program_name(cmd))
        }
    }

    /// Run with stdout+stderr appended to the log. Err says why it failed,
    /// from this command's own output (stderr first: errors go there, and
    /// it isn't ordered with stdout); callers say what was being done.
    pub fn run_logged(&self, cmd: &mut Command, stdin: Option<&[u8]>) -> Result<(), String> {
        self.log_line(&format!("$ {}", show(cmd)));
        let f = File::options()
            .create(true)
            .append(true)
            .open(self.log)
            .map_err(|e| format!("the log {} can't be written: {e}", self.log.display()))?;
        // Where this command's output starts in the log.
        let start = f.metadata().map(|m| m.len()).unwrap_or(0);
        let mut f2 = f.try_clone().map_err(|e| e.to_string())?;
        cmd.stdout(f).stderr(Stdio::piped());
        cmd.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = cmd.spawn().map_err(|e| self.spawn_error(cmd, e))?;
        // Copy stderr into the log, keeping its tail.
        let mut err = child.stderr.take();
        let tee = std::thread::spawn(move || {
            const KEEP: usize = 64 * 1024;
            let mut tail = Vec::new();
            let mut buf = [0u8; 8192];
            while let Some(Ok(n @ 1..)) = err.as_mut().map(|e| std::io::Read::read(e, &mut buf)) {
                let _ = f2.write_all(&buf[..n]);
                tail.extend_from_slice(&buf[..n]);
                if tail.len() > 2 * KEEP {
                    tail.drain(..tail.len() - KEEP);
                }
            }
            tail
        });
        if let (Some(data), Some(mut si)) = (stdin, child.stdin.take()) {
            let _ = si.write_all(data);
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        let stderr = tee.join().unwrap_or_default();
        if status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&stderr);
        if crate::errors::failure_reason(&stderr).is_some() {
            return Err(crate::errors::reason(&stderr, status));
        }
        let log = std::fs::read(self.log).unwrap_or_default();
        let output = String::from_utf8_lossy(log.get(start as usize..).unwrap_or_default());
        Err(crate::errors::reason(&output, status))
    }

    /// Run and capture stdout. The command and its stderr go to the log; Err
    /// says why it failed.
    fn capture(&self, cmd: &mut Command) -> Result<String, String> {
        let out = cmd
            .stdin(Stdio::null())
            .output()
            .map_err(|e| self.spawn_error(cmd, e))?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !stderr.trim().is_empty() {
            if !out.status.success() {
                self.log_line(&format!("$ {}", show(cmd)));
            }
            self.log_line(stderr.trim_end());
        }
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).to_string())
        } else {
            Err(crate::errors::reason(&stderr, out.status))
        }
    }
}

/// Whether Docker can be used: a plain message if not (not installed, not
/// running, no permission).
pub fn check_docker(ctx: &Ctx) -> Result<(), String> {
    let mut cmd = ctx.cmd();
    cmd.args(["version", "--format", "{{.Server.Version}}"]);
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| ctx.spawn_error(&cmd, e))?;
    if out.status.success() && !out.stdout.trim_ascii().is_empty() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    ctx.log_line(&format!("$ {}\n{}", show(&cmd), stderr.trim_end()));
    Err(crate::errors::docker_problem(&stderr).unwrap_or_else(|| {
        let why = stderr
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(crate::errors::tidy);
        match why {
            Some(w) => format!("Docker isn't working: {w}"),
            None => "Docker isn't working.".into(),
        }
    }))
}

/// The program's file name and first argument, e.g. `docker build`.
fn program_name(cmd: &Command) -> String {
    let program = Path::new(cmd.get_program())
        .file_name()
        .unwrap_or(cmd.get_program());
    std::iter::once(program)
        .chain(cmd.get_args().take(1))
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

fn show(cmd: &Command) -> String {
    std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(|a| a.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Image tag used for a workspace's build (and its UID-remapped variant).
pub fn image_name(spec: &Spec) -> String {
    format!("devcontainer-hx-{}", crate::util::workspace_id(&spec.root))
}

/// The existing container for this workspace + config, if any.
pub fn find(ctx: &Ctx, spec: &Spec) -> Result<Option<Existing>, String> {
    let out = ctx
        .capture(ctx.cmd().args([
            "ps",
            "-a",
            "--no-trunc",
            "--filter",
            &format!("label={LABEL_FOLDER}={}", spec.root.display()),
            "--filter",
            &format!("label={LABEL_CONFIG}={}", spec.config_file.display()),
            "--format",
            &format!("{{{{.ID}}}}\t{{{{.State}}}}\t{{{{.Label \"{LABEL_HASH}\"}}}}"),
        ]))
        .map_err(|e| context("Looking for the container", e))?;
    Ok(out.lines().next().map(|l| {
        let mut f = l.split('\t');
        Existing {
            id: f.next().unwrap_or("").to_string(),
            running: f.next() == Some("running"),
            config_hash: f.next().unwrap_or("").to_string(),
        }
    }))
}

/// `docker run` arguments (without the leading "run").
pub fn run_args(
    spec: &Spec,
    image: &str,
    config_hash: &str,
    extra_mounts: &[String],
) -> Vec<String> {
    let mut a: Vec<String> = vec!["-d".into()];
    for (k, v) in [
        (LABEL_FOLDER, spec.root.display().to_string()),
        (LABEL_CONFIG, spec.config_file.display().to_string()),
        (LABEL_HASH, config_hash.to_string()),
    ] {
        a.push("--label".into());
        a.push(format!("{k}={v}"));
    }
    for m in std::iter::once(&spec.workspace_mount)
        .chain(&spec.mounts)
        .chain(extra_mounts)
    {
        a.push("--mount".into());
        a.push(m.clone());
    }
    for (k, v) in &spec.container_env {
        a.push("-e".into());
        a.push(format!("{k}={v}"));
    }
    if let Some(u) = &spec.container_user {
        a.push("-u".into());
        a.push(u.clone());
    }
    if spec.privileged {
        a.push("--privileged".into());
    }
    if spec.init {
        a.push("--init".into());
    }
    for c in &spec.cap_add {
        a.push(format!("--cap-add={c}"));
    }
    for s in &spec.security_opt {
        a.push(format!("--security-opt={s}"));
    }
    a.extend(spec.run_args.iter().cloned());
    if spec.override_command {
        a.extend([
            "--entrypoint".into(),
            "/bin/sh".into(),
            image.into(),
            "-c".into(),
            KEEP_ALIVE.into(),
            "-".into(),
        ]);
    } else {
        a.push(image.into());
    }
    a
}

fn ensure_image(ctx: &Ctx, spec: &Spec, opts: &UpOptions) -> Result<String, String> {
    match &spec.source {
        Source::Image(img) => {
            if ctx
                .capture(
                    ctx.cmd()
                        .args(["image", "inspect", "--format", "{{.Id}}", img]),
                )
                .is_err()
            {
                (ctx.step)("pulling");
                ctx.run_logged(ctx.cmd().args(["pull", img]), None)
                    .map_err(|e| context(&format!("Pulling the image {img}"), e))?;
            }
            Ok(img.clone())
        }
        Source::Build {
            dockerfile,
            context,
            args,
            target,
            options,
        } => {
            (ctx.step)("building");
            let tag = image_name(spec);
            let mut c = ctx.cmd();
            c.arg("build").arg("-f").arg(dockerfile).arg("-t").arg(&tag);
            for (k, v) in args {
                c.arg("--build-arg").arg(format!("{k}={v}"));
            }
            if let Some(t) = target {
                c.arg("--target").arg(t);
            }
            if opts.no_cache {
                c.arg("--no-cache").arg("--pull");
            }
            c.args(options).arg(context);
            ctx.run_logged(&mut c, None)
                .map_err(|e| crate::errors::context("Building the image", e))?;
            Ok(tag)
        }
    }
}

fn image_user(ctx: &Ctx, image: &str) -> String {
    ctx.capture(
        ctx.cmd()
            .args(["image", "inspect", "--format", "{{.Config.User}}", image]),
    )
    .map(|s| s.trim().to_string())
    .unwrap_or_default()
}

/// The image to run: `image`, or a UID-remapped variant of it.
fn uid_image(
    ctx: &Ctx,
    spec: &Spec,
    image: &str,
    remote_user: &str,
    img_user: &str,
) -> Result<String, String> {
    let Some((uid, gid)) = ctx.host_ids else {
        return Ok(image.to_string());
    };
    if !spec.update_remote_user_uid
        || uid == 0
        || remote_user == "root"
        || remote_user.chars().all(|c| c.is_ascii_digit())
    {
        return Ok(image.to_string());
    }
    (ctx.step)("building");
    let tag = format!("{}-uid", image_name(spec));
    let user = if img_user.is_empty() {
        "root"
    } else {
        img_user
    };
    ctx.run_logged(
        ctx.cmd().args([
            "build",
            "-t",
            &tag,
            "--build-arg",
            &format!("BASE_IMAGE={image}"),
            "--build-arg",
            &format!("REMOTE_USER={remote_user}"),
            "--build-arg",
            &format!("NEW_UID={uid}"),
            "--build-arg",
            &format!("NEW_GID={gid}"),
            "--build-arg",
            &format!("IMAGE_USER={user}"),
            "-",
        ]),
        Some(UID_DOCKERFILE.as_bytes()),
    )
    .map_err(|e| context("Matching the container user's UID to yours", e))?;
    Ok(tag)
}

/// `docker exec` arguments (without the leading "exec") running `argv` as
/// the remote user in the workspace folder.
pub fn exec_args(
    c: &Container,
    tty: bool,
    env: &BTreeMap<String, String>,
    argv: &[String],
) -> Vec<String> {
    let mut a: Vec<String> = vec!["-i".into()];
    if tty {
        a.push("-t".into());
    }
    a.extend([
        "-u".into(),
        c.remote_user.clone(),
        "-w".into(),
        c.workspace_folder.clone(),
    ]);
    let mut merged = c.env.clone();
    merged.extend(env.iter().map(|(k, v)| (k.clone(), v.clone())));
    for (k, v) in merged {
        a.push("-e".into());
        a.push(format!("{k}={v}"));
    }
    a.push(c.id.clone());
    a.extend(argv.iter().cloned());
    a
}

/// Run a lifecycle command in the container (parallel parts concurrently).
fn run_lifecycle(ctx: &Ctx, c: &Container, name: &str, l: &Lifecycle) -> Result<(), String> {
    ctx.log_line(&format!("--- {name}"));
    match l {
        Lifecycle::Shell(s) => exec_logged(ctx, c, &["/bin/sh".into(), "-c".into(), s.clone()]),
        Lifecycle::Argv(argv) => exec_logged(ctx, c, argv),
        Lifecycle::Parallel(parts) => std::thread::scope(|scope| {
            let handles: Vec<_> = parts
                .iter()
                .map(|(n, p)| scope.spawn(move || run_lifecycle(ctx, c, n, p)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err("panicked".into())))
                .collect::<Result<Vec<_>, _>>()
                .map(|_| ())
        }),
    }
    .map_err(|e| format!("{name} failed: {e}"))
}

fn exec_logged(ctx: &Ctx, c: &Container, argv: &[String]) -> Result<(), String> {
    let mut cmd = ctx.cmd();
    cmd.arg("exec")
        .args(exec_args(c, false, &BTreeMap::new(), argv));
    ctx.run_logged(&mut cmd, None)
}

fn run_host(ctx: &Ctx, spec: &Spec, l: &Lifecycle) -> Result<(), String> {
    ctx.log_line("--- initializeCommand (host)");
    let mut cmd = match l {
        Lifecycle::Shell(s) => {
            let mut c = Command::new("/bin/sh");
            c.arg("-c").arg(s);
            c
        }
        Lifecycle::Argv(argv) => {
            let mut c = Command::new(&argv[0]);
            c.args(&argv[1..]);
            c
        }
        Lifecycle::Parallel(parts) => {
            for (_, p) in parts {
                run_host(ctx, spec, p)?;
            }
            return Ok(());
        }
    };
    cmd.current_dir(&spec.root);
    ctx.run_logged(&mut cmd, None)
        .map_err(|e| format!("initializeCommand failed: {e}"))
}

/// The user's environment as a login/interactive shell sees it.
fn probe_env(ctx: &Ctx, c: &Container, mode: &str) -> BTreeMap<String, String> {
    let flags = match mode {
        "none" => return BTreeMap::new(),
        "loginShell" => "-lc",
        "interactiveShell" => "-ic",
        _ => "-lic",
    };
    let script = format!(
        "s=$(getent passwd \"$(id -un)\" 2>/dev/null | cut -d: -f7); [ -x \"$s\" ] || s=/bin/sh; exec \"$s\" {flags} 'printf \"DCHXENV\\0\"; env -0'"
    );
    let mut cmd = ctx.cmd();
    cmd.arg("exec").args(exec_args(
        c,
        false,
        &BTreeMap::new(),
        &["/bin/sh".into(), "-c".into(), script],
    ));
    let Ok(out) = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output() else {
        return BTreeMap::new();
    };
    parse_env_probe(&out.stdout)
}

/// Login shells often reset PATH (Debian's /etc/profile does), dropping
/// entries the image set with `ENV PATH=...`, such as a venv. Put the image's
/// entries the shell dropped in front, in the image's order, then the shell's.
pub fn merge_path(probed: &str, image: &str) -> String {
    let have: Vec<&str> = probed.split(':').collect();
    let mut out: Vec<&str> = Vec::new();
    for p in image.split(':') {
        if !p.is_empty() && !have.contains(&p) && !out.contains(&p) {
            out.push(p);
        }
    }
    out.extend(have.into_iter().filter(|p| !p.is_empty()));
    out.join(":")
}

pub fn parse_env_probe(out: &[u8]) -> BTreeMap<String, String> {
    let text = String::from_utf8_lossy(out);
    let Some(start) = text.find("DCHXENV\0") else {
        return BTreeMap::new();
    };
    text[start + 8..]
        .split('\0')
        .filter_map(|kv| kv.split_once('='))
        .filter(|(k, _)| {
            !k.is_empty()
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !matches!(
                    *k,
                    "_" | "PWD" | "OLDPWD" | "SHLVL" | "HOSTNAME" | "TERM" | "COLUMNS" | "LINES"
                )
        })
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Resolve `${containerEnv:X}` in remoteEnv against the container's env.
fn resolve_remote_env(
    spec: &Spec,
    container_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    spec.remote_env
        .iter()
        .map(|(k, v)| {
            let mut s = v.clone();
            // Search on after each value put in, which may itself hold `${`.
            let mut from = 0;
            while let Some(i) = s[from..].find("${containerEnv:").map(|i| from + i) {
                let Some(j) = s[i..].find('}') else { break };
                let spec = &s[i + 15..i + j];
                let (name, default) = spec.split_once(':').unwrap_or((spec, ""));
                let val = container_env
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| default.to_string());
                s.replace_range(i..i + j + 1, &val);
                from = i + val.len();
            }
            (k.clone(), s)
        })
        .collect()
}

/// Create (or reuse, start) the container and run the lifecycle commands.
pub fn up(ctx: &Ctx, spec: &Spec, opts: &UpOptions) -> Result<Container, String> {
    for k in &spec.ignored {
        ctx.log_line(&format!("note: \"{k}\" is not supported and was ignored"));
    }
    let hash = crate::spec::config_hash(spec);
    let mut existing = find(ctx, spec)?;
    let missing_mount = existing
        .as_ref()
        .is_some_and(|e| !has_volumes(ctx, &e.id, &opts.extra_mounts));
    if missing_mount {
        ctx.log_line("note: the container lacks the editor volume; recreating it");
    }
    if let (true, Some(e)) = (opts.rebuild || opts.no_cache || missing_mount, &existing) {
        (ctx.step)("removing");
        ctx.run_logged(ctx.cmd().args(["rm", "-f", &e.id]), None)
            .map_err(|e| context("Removing the old container", e))?;
        existing = None;
    }
    let (id, created, started, config_changed, image_for_user) = match existing {
        Some(e) => {
            if !e.running {
                (ctx.step)("starting");
                ctx.run_logged(ctx.cmd().args(["start", &e.id]), None)
                    .map_err(|e| context("Starting the container", e))?;
            }
            let img = ctx
                .capture(
                    ctx.cmd()
                        .args(["inspect", "--format", "{{.Config.Image}}", &e.id]),
                )
                .map_err(|e| context("Inspecting the container", e))?
                .trim()
                .to_string();
            (
                e.id.clone(),
                false,
                !e.running,
                !e.config_hash.is_empty() && e.config_hash != hash,
                img,
            )
        }
        None => {
            if let Some(l) = &spec.initialize_command {
                run_host(ctx, spec, l)?;
            }
            let image = ensure_image(ctx, spec, opts)?;
            let img_user = image_user(ctx, &image);
            let remote_user = remote_user(spec, &img_user);
            let run_image = uid_image(ctx, spec, &image, &remote_user, &img_user)?;
            (ctx.step)("starting");
            let mut c = ctx.cmd();
            c.arg("run")
                .args(run_args(spec, &run_image, &hash, &opts.extra_mounts));
            ctx.log_line(&format!("$ {}", show(&c)));
            let id = ctx
                .capture(&mut c)
                .map_err(|e| context("Creating the container", e))?
                .trim()
                .to_string();
            (id, true, true, false, image)
        }
    };
    let img_user = image_user(ctx, &image_for_user);
    let container_env = inspect_env(ctx, &id);
    let mut c = Container {
        id,
        remote_user: remote_user(spec, &img_user),
        workspace_folder: spec.workspace_folder.clone(),
        env: BTreeMap::new(),
        created,
        config_changed,
        ssh_agent: false,
        git_credentials: false,
    };
    if let Some(script) = &opts.root_setup {
        ctx.run_logged(
            ctx.cmd()
                .args(["exec", "-u", "0", &c.id, "/bin/sh", "-c", script]),
            None,
        )
        .map_err(|e| context("Preparing the container", e))?;
    }
    (ctx.step)("probing");
    let mut env = probe_env(ctx, &c, &spec.user_env_probe);
    if let (Some(probed), Some(image)) = (env.get("PATH"), container_env.get("PATH")) {
        let merged = merge_path(probed, image);
        env.insert("PATH".into(), merged);
    }
    env.extend(opts.git_identity.clone());
    env.extend(resolve_remote_env(spec, &container_env));
    c.env = env;
    // Before the lifecycle commands, which may clone over SSH. A remoteEnv
    // SSH_AUTH_SOCK wins.
    if let (Some(agent), false) = (
        &opts.ssh_agent,
        spec.remote_env.contains_key("SSH_AUTH_SOCK"),
    ) {
        match crate::relay::forward_agent(ctx, &c, agent) {
            Ok(()) => {
                c.env
                    .insert("SSH_AUTH_SOCK".into(), crate::relay::AGENT_SOCK.into());
                c.ssh_agent = true;
            }
            Err(e) => ctx.log_line(&format!("note: SSH agent not forwarded: {e}")),
        }
    }
    if opts.git_credentials {
        match crate::git::forward_credentials(ctx, &c, &spec.root) {
            Ok(()) => c.git_credentials = true,
            Err(e) => ctx.log_line(&format!("note: git credentials not forwarded: {e}")),
        }
    }
    if created {
        for (name, l) in [
            ("onCreateCommand", &spec.on_create_command),
            ("updateContentCommand", &spec.update_content_command),
            ("postCreateCommand", &spec.post_create_command),
        ] {
            if let Some(l) = l {
                (ctx.step)("running-lifecycle");
                run_lifecycle(ctx, &c, name, l)?;
            }
        }
    }
    if started {
        if let Some(l) = &spec.post_start_command {
            run_lifecycle(ctx, &c, "postStartCommand", l)?;
        }
    }
    Ok(c)
}

/// Whether the container has the named volumes of `mounts` mounted.
fn has_volumes(ctx: &Ctx, id: &str, mounts: &[String]) -> bool {
    let names = ctx
        .capture(ctx.cmd().args([
            "inspect",
            "--format",
            "{{range .Mounts}}{{.Name}} {{end}}",
            id,
        ]))
        .unwrap_or_default();
    let have: Vec<&str> = names.split_whitespace().collect();
    mounts
        .iter()
        .filter_map(|m| volume_source(m))
        .all(|v| have.contains(&v.as_str()))
}

/// `source=` of a `type=volume` mount string.
pub fn volume_source(mount: &str) -> Option<String> {
    let fields: Vec<(&str, &str)> = mount.split(',').filter_map(|f| f.split_once('=')).collect();
    let is_volume = fields.iter().any(|(k, v)| *k == "type" && *v == "volume");
    let source = fields
        .iter()
        .find(|(k, _)| *k == "source" || *k == "src")
        .map(|(_, v)| v.to_string());
    if is_volume {
        source
    } else {
        None
    }
}

/// Run postAttachCommand (each time an editor or shell attaches).
pub fn attach(ctx: &Ctx, spec: &Spec, c: &Container) -> Result<(), String> {
    match &spec.post_attach_command {
        Some(l) => run_lifecycle(ctx, c, "postAttachCommand", l),
        None => Ok(()),
    }
}

fn remote_user(spec: &Spec, img_user: &str) -> String {
    spec.remote_user
        .clone()
        .or_else(|| spec.container_user.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if img_user.is_empty() {
                "root".into()
            } else {
                img_user.to_string()
            }
        })
}

fn inspect_env(ctx: &Ctx, id: &str) -> BTreeMap<String, String> {
    ctx.capture(
        ctx.cmd()
            .args(["inspect", "--format", "{{json .Config.Env}}", id]),
    )
    .ok()
    .and_then(|s| serde_json::from_str::<Vec<String>>(s.trim()).ok())
    .unwrap_or_default()
    .into_iter()
    .filter_map(|kv| {
        kv.split_once('=')
            .map(|(k, v)| (k.to_string(), v.to_string()))
    })
    .collect()
}

/// Copy files into the container as the remote user: `entries` paths are
/// relative to `dest` (e.g. `$HOME/.config`).
pub fn put_files(
    ctx: &Ctx,
    c: &Container,
    dest: &str,
    entries: &[crate::util::Entry],
) -> Result<(), String> {
    let bytes = crate::util::tar(entries).map_err(|e| e.to_string())?;
    let script = format!("d=\"{dest}\"; mkdir -p \"$d\" && tar -xf - -C \"$d\"");
    let mut cmd = ctx.cmd();
    cmd.arg("exec").args(exec_args(
        c,
        false,
        &BTreeMap::new(),
        &["/bin/sh".into(), "-c".into(), script],
    ));
    ctx.run_logged(&mut cmd, Some(&bytes))
        .map_err(|e| context("Copying your editor config into the container", e))
}

/// Run a short command in the container as the remote user; stdout.
pub fn exec_capture(ctx: &Ctx, c: &Container, argv: &[String]) -> Result<String, String> {
    let mut cmd = ctx.cmd();
    cmd.arg("exec")
        .args(exec_args(c, false, &BTreeMap::new(), argv));
    ctx.capture(&mut cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::from_value;
    use serde_json::json;

    fn spec(v: serde_json::Value) -> Spec {
        from_value(
            Path::new("/home/me/proj"),
            Path::new("/home/me/proj/.devcontainer/devcontainer.json"),
            &v,
            &|_| None,
        )
        .unwrap()
    }

    #[test]
    fn run_args_golden() {
        let s = spec(json!({
            "image": "img",
            "containerEnv": {"A": "1"},
            "mounts": ["type=volume,source=v,target=/v"],
            "runArgs": ["--network=host"],
            "privileged": true,
            "capAdd": ["SYS_PTRACE"],
            "containerUser": "dev"
        }));
        let a = run_args(
            &s,
            "img-uid",
            "h1",
            &["type=volume,source=ed,target=/opt/hx-steel".into()],
        );
        let expected: Vec<String> = [
            "-d",
            "--label",
            "devcontainer.local_folder=/home/me/proj",
            "--label",
            "devcontainer.config_file=/home/me/proj/.devcontainer/devcontainer.json",
            "--label",
            "dev.hx.config_hash=h1",
            "--mount",
            "type=bind,source=/home/me/proj,target=/workspaces/proj",
            "--mount",
            "type=volume,source=v,target=/v",
            "--mount",
            "type=volume,source=ed,target=/opt/hx-steel",
            "-e",
            "A=1",
            "-u",
            "dev",
            "--privileged",
            "--cap-add=SYS_PTRACE",
            "--network=host",
            "--entrypoint",
            "/bin/sh",
            "img-uid",
            "-c",
            KEEP_ALIVE,
            "-",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(a, expected);
    }

    #[test]
    fn program_names() {
        let mut c = Command::new("/usr/local/bin/docker");
        c.args(["build", "-t", "x"]);
        assert_eq!(program_name(&c), "docker build");
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "make init"]);
        assert_eq!(program_name(&c), "sh -c");
        assert_eq!(program_name(&Command::new("./init.sh")), "init.sh");
    }

    #[test]
    fn merge_path_keeps_image_entries_the_login_shell_dropped() {
        let image = "/opt/venv/bin:/usr/local/bin:/usr/bin:/bin";
        let login = "/home/dev/.local/bin:/usr/local/bin:/usr/bin:/bin";
        assert_eq!(
            merge_path(login, image),
            "/opt/venv/bin:/home/dev/.local/bin:/usr/local/bin:/usr/bin:/bin"
        );
        assert_eq!(merge_path(image, image), image);
    }

    #[test]
    fn volume_sources() {
        assert_eq!(
            volume_source("type=volume,source=v1,target=/x,readonly").as_deref(),
            Some("v1")
        );
        assert_eq!(volume_source("type=bind,source=/a,target=/b"), None);
    }

    #[test]
    fn no_override_command_runs_the_image_cmd() {
        let s = spec(json!({"image": "img", "overrideCommand": false}));
        assert_eq!(run_args(&s, "img", "h", &[]).last().unwrap(), "img");
    }

    #[test]
    fn exec_args_and_users() {
        let c = Container {
            id: "cid".into(),
            remote_user: "dev".into(),
            workspace_folder: "/workspaces/proj".into(),
            env: BTreeMap::from([("PATH".into(), "/x".into())]),
            created: false,
            config_changed: false,
            ssh_agent: false,
            git_credentials: false,
        };
        let extra = BTreeMap::from([("COLORTERM".into(), "truecolor".into())]);
        assert_eq!(
            exec_args(&c, true, &extra, &["hx".into(), ".".into()]),
            [
                "-i",
                "-t",
                "-u",
                "dev",
                "-w",
                "/workspaces/proj",
                "-e",
                "COLORTERM=truecolor",
                "-e",
                "PATH=/x",
                "cid",
                "hx",
                "."
            ]
        );
        let s = spec(json!({"image": "i"}));
        assert_eq!(remote_user(&s, ""), "root");
        assert_eq!(remote_user(&s, "vscode"), "vscode");
        let s = spec(json!({"image": "i", "containerUser": "c"}));
        assert_eq!(remote_user(&s, "vscode"), "c");
        let s = spec(json!({"image": "i", "containerUser": "c", "remoteUser": "r"}));
        assert_eq!(remote_user(&s, "vscode"), "r");
    }

    #[test]
    fn env_probe_parsing_skips_shell_noise() {
        let out = b"motd noise\nDCHXENV\0PATH=/a:/b\0PWD=/x\0MULTI=line1\nline2\0_=/usr/bin/env\0";
        let env = parse_env_probe(out);
        assert_eq!(env.get("PATH").unwrap(), "/a:/b");
        assert_eq!(env.get("MULTI").unwrap(), "line1\nline2");
        assert!(!env.contains_key("PWD") && !env.contains_key("_"));
        assert!(parse_env_probe(b"no marker").is_empty());
    }

    #[test]
    fn remote_env_container_vars() {
        let s = spec(
            json!({"image": "i", "remoteEnv": {"PATH": "${containerEnv:PATH}:/extra", "X": "${containerEnv:NOPE:dflt}"}}),
        );
        let ce = BTreeMap::from([("PATH".to_string(), "/usr/bin".to_string())]);
        let r = resolve_remote_env(&s, &ce);
        assert_eq!(r["PATH"], "/usr/bin:/extra");
        assert_eq!(r["X"], "dflt");
        // A value that itself looks like a variable is put in as is.
        let s = spec(json!({"image": "i", "remoteEnv": {
            "Y": "${containerEnv:SELF}+${containerEnv:A}",
            "Z": "${containerEnv:A"
        }}));
        let ce = BTreeMap::from([
            ("SELF".to_string(), "${containerEnv:SELF}".to_string()),
            ("A".to_string(), "a".to_string()),
        ]);
        let r = resolve_remote_env(&s, &ce);
        assert_eq!(r["Y"], "${containerEnv:SELF}+a");
        assert_eq!(r["Z"], "${containerEnv:A");
    }
}
