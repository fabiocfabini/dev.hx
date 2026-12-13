//! Live tests against Docker: `cargo test -p dc-core -- --ignored`.
//! Uses a scratch copy of the Python example under ~/.cache (Docker Desktop
//! only shares $HOME).

use std::path::{Path, PathBuf};
use std::process::Command;

use dc_core::engine::{self, Ctx, UpOptions};

fn sh(cmd: &str) -> String {
    let o = Command::new("sh").arg("-c").arg(cmd).output().unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn scratch(name: &str, devcontainer_json: &str, dockerfile: Option<&str>) -> PathBuf {
    let root = PathBuf::from(std::env::var("HOME").unwrap())
        .join(".cache/dc-core-live")
        .join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".devcontainer")).unwrap();
    std::fs::write(
        root.join(".devcontainer/devcontainer.json"),
        devcontainer_json,
    )
    .unwrap();
    if let Some(df) = dockerfile {
        std::fs::write(root.join(".devcontainer/Dockerfile"), df).unwrap();
    }
    root
}

fn ids() -> Option<(u32, u32)> {
    Some((sh("id -u").parse().ok()?, sh("id -g").parse().ok()?))
}

fn up(root: &Path, opts: &UpOptions) -> Result<engine::Container, String> {
    let log = root.join("up.log");
    let spec = dc_core::spec::load(root, &dc_core::discovery::config_in(root).unwrap(), &|k| {
        std::env::var(k).ok()
    })?;
    let ctx = Ctx {
        docker: "docker".into(),
        log: &log,
        step: &|s| eprintln!("step {s}"),
        host_ids: ids(),
    };
    engine::up(&ctx, &spec, opts)
}

fn cleanup(root: &Path) {
    sh(&format!(
        "docker rm -f $(docker ps -aq --filter label=devcontainer.local_folder={}) >/dev/null 2>&1",
        root.display()
    ));
}

const PY_DOCKERFILE: &str =
    "FROM python:3.12-slim-bookworm\nRUN useradd -m -s /bin/bash -u 1500 dev\nUSER dev\n";

#[test]
#[ignore]
fn dockerfile_project_uid_lifecycle_reuse_rebuild() {
    let root = scratch(
        "py",
        r#"{
  // JSONC with a comment and trailing comma
  "name": "live-py",
  "build": { "dockerfile": "Dockerfile" },
  "remoteUser": "dev",
  "remoteEnv": { "GREETING": "hi-${containerEnv:PYTHON_VERSION}" },
  "postCreateCommand": "touch /tmp/post-create && echo created > ${containerWorkspaceFolder}/created.txt",
  "postStartCommand": ["sh", "-c", "date >> /tmp/post-start"],
  "forwardPorts": [8000],
}"#,
        Some(PY_DOCKERFILE),
    );
    cleanup(&root);
    let c = up(&root, &UpOptions::default()).expect("up");
    assert!(c.created);
    assert_eq!(c.remote_user, "dev");
    assert_eq!(c.workspace_folder, "/workspaces/py");
    // UID remapped to the host user: files written in the container are ours.
    let host_uid = sh("id -u");
    assert_eq!(sh(&format!("docker exec -u dev {} id -u", c.id)), host_uid);
    let meta = std::fs::metadata(root.join("created.txt"))
        .expect("postCreateCommand wrote into the workspace");
    use std::os::unix::fs::MetadataExt;
    assert_eq!(meta.uid().to_string(), host_uid);
    assert!(
        c.env
            .get("GREETING")
            .is_some_and(|g| g.starts_with("hi-3.12")),
        "{:?}",
        c.env.get("GREETING")
    );
    assert!(c.env.contains_key("PATH"), "env probe ran");
    let log = std::fs::read_to_string(root.join("up.log")).unwrap();
    assert!(log.contains("\"forwardPorts\" is not supported"));

    // Reuse: same container, no lifecycle re-run.
    let again = up(&root, &UpOptions::default()).expect("reuse");
    assert_eq!(again.id, c.id);
    assert!(!again.created && !again.config_changed);
    assert_eq!(
        sh(&format!(
            "docker exec {} sh -c 'wc -l < /tmp/post-start'",
            c.id
        )),
        "1"
    );

    // Stopped container: started again, postStart re-runs.
    sh(&format!("docker stop -t 1 {}", c.id));
    let started = up(&root, &UpOptions::default()).expect("start");
    assert_eq!(started.id, c.id);
    assert_eq!(
        sh(&format!(
            "docker exec {} sh -c 'wc -l < /tmp/post-start'",
            c.id
        )),
        "2"
    );

    // Config change is detected; rebuild makes a new container.
    std::fs::write(
        root.join(".devcontainer/Dockerfile"),
        format!("{PY_DOCKERFILE}# changed\n"),
    )
    .unwrap();
    assert!(up(&root, &UpOptions::default()).unwrap().config_changed);
    let rebuilt = up(
        &root,
        &UpOptions {
            rebuild: true,
            ..Default::default()
        },
    )
    .expect("rebuild");
    assert_ne!(rebuilt.id, c.id);
    assert!(rebuilt.created && !rebuilt.config_changed);
    cleanup(&root);
}

#[test]
#[ignore]
fn image_project_with_mounts_and_env() {
    let root = scratch(
        "img",
        r#"{ "image": "debian:bookworm-slim",
             "containerEnv": { "FROM_HOST": "${localEnv:HOME}" },
             "mounts": ["source=dc-core-live-vol,target=/data,type=volume"],
             "workspaceFolder": "/src" ,
             "workspaceMount": "source=${localWorkspaceFolder},target=/src,type=bind" }"#,
        None,
    );
    cleanup(&root);
    let c = up(&root, &UpOptions::default()).expect("up");
    assert_eq!(c.remote_user, "root");
    let home = std::env::var("HOME").unwrap();
    assert_eq!(
        sh(&format!(
            "docker exec {} sh -c 'echo $FROM_HOST; test -d /data && echo data; pwd'",
            c.id
        )),
        format!("{home}\ndata\n/")
    );
    assert_eq!(
        sh(&format!("docker exec -w /src {} ls .devcontainer", c.id)),
        "devcontainer.json"
    );
    cleanup(&root);
    sh("docker volume rm dc-core-live-vol >/dev/null 2>&1");
}

#[test]
#[ignore]
fn features_are_refused_before_docker_runs() {
    let root = scratch(
        "feat",
        r#"{ "image": "debian:bookworm-slim", "features": { "ghcr.io/devcontainers/features/node:1": {} } }"#,
        None,
    );
    let e = up(&root, &UpOptions::default()).unwrap_err();
    assert!(e.contains("Features are not supported"), "{e}");
}

#[test]
#[ignore]
fn editor_image_volume_and_user_setup() {
    let log = PathBuf::from(std::env::var("HOME").unwrap()).join(".cache/dc-core-live/editor.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let ctx = Ctx {
        docker: "docker".into(),
        log: &log,
        step: &|s| eprintln!("step {s}"),
        host_ids: ids(),
    };
    let volume = dc_core::editor::ensure(&ctx).expect("editor image + volume");
    assert_eq!(volume, dc_core::editor::volume_name());
    // Second call is a cheap no-op.
    let t = std::time::Instant::now();
    dc_core::editor::ensure(&ctx).unwrap();
    assert!(t.elapsed().as_secs() < 20);

    // A Python project with the volume: the editor runs, plugins load.
    let root = scratch(
        "ed",
        r#"{ "build": { "dockerfile": "Dockerfile" }, "remoteUser": "dev" }"#,
        Some(PY_DOCKERFILE),
    );
    cleanup(&root);
    let spec = dc_core::spec::load(
        &root,
        &dc_core::discovery::config_in(&root).unwrap(),
        &|k| std::env::var(k).ok(),
    )
    .unwrap();
    let rlog = root.join("up.log");
    let rctx = Ctx {
        docker: "docker".into(),
        log: &rlog,
        step: &|s| eprintln!("step {s}"),
        host_ids: ids(),
    };
    let opts = dc_core::editor::with_editor(UpOptions::default());
    let c = engine::up(&rctx, &spec, &opts).expect("up");
    // A host config with one pure-Scheme plugin, one excluded and one native.
    let host = root.join("host");
    for (f, body) in [
        (
            "helix/init.scm",
            "(require \"demo-cog/demo.scm\")\n(require \"skipped/s.scm\")\n(demo-hello)\n",
        ),
        ("helix/config.toml", "theme = \"dark_plus\"\n"),
        ("cogs/demo-cog/cog.scm", "(define package-name 'demo-cog)\n"),
        (
            "cogs/demo-cog/demo.scm",
            "(provide demo-hello)\n(define (demo-hello) (void))\n",
        ),
        ("cogs/skipped/s.scm", "(provide nothing)\n"),
        ("cogs/native/cog.scm", "(define dylibs '((#:name \"x\")))\n"),
    ] {
        std::fs::create_dir_all(host.join(f).parent().unwrap()).unwrap();
        std::fs::write(host.join(f), body).unwrap();
    }
    let (helix, cogs) = (host.join("helix"), host.join("cogs"));
    let exclude = vec!["skipped".to_string()];
    let mirror = dc_core::editor::HostMirror {
        helix_dir: &helix,
        cogs_dir: Some(&cogs),
        exclude: &exclude,
        themes: dc_core::util::SyncThemes::Current,
    };
    dc_core::editor::setup_user(&rctx, &c, Some(&mirror)).expect("setup");
    let check = engine::exec_capture(
        &rctx,
        &c,
        &["/bin/sh".into(), "-c".into(), "ls ~/.local/share/steel/cogs; readlink ~/.local/share/steel/native; ls ~/.local/share/steel/native/; cat ~/.config/helix/init.scm; test -f ~/.local/share/steel/cogs/demo-cog/demo.scm && echo has-demo-cog; test -e ~/.local/share/steel/cogs/skipped -o -e ~/.local/share/steel/cogs/native || echo no-skipped; test -f ~/.config/helix/config.toml && echo has-config; /opt/hx-steel/bin/hx --version; touch /opt/hx-steel/x 2>/dev/null || echo read-only".into()],
    )
    .unwrap();
    for want in [
        "devcontainer-hx",
        "notify",
        "/opt/hx-steel/steel/native",
        "libdc_native.so",
        "managed-by",
        "mirrored from the host",
        ";; not available in the container: (require \"skipped/s.scm\")",
        "has-demo-cog",
        "no-skipped",
        "has-config",
        "helix",
        "read-only",
    ] {
        assert!(check.contains(want), "{want} missing in:\n{check}");
    }
    // The editor starts headless and loads the plugins without errors.
    let run = engine::exec_capture(
        &rctx,
        &c,
        &["/bin/sh".into(), "-c".into(), "HELIX_RUNTIME=/opt/hx-steel/runtime HX_DEVCONTAINER=1 timeout 8 script -qec '/opt/hx-steel/bin/hx --log /tmp/hx.log /dev/null' /dev/null </dev/null >/dev/null 2>&1; grep -ciE 'panick|error' /tmp/hx.log || true".into()],
    )
    .unwrap();
    assert_eq!(run.trim(), "0", "errors in the container editor log");

    // A new editor version: added to the volume, the same container is kept
    // and linked to it. (A copy of this version stands in for the new one.)
    let link = |c: &engine::Container| {
        engine::exec_capture(&rctx, c, &["readlink".into(), "/opt/hx-steel".into()])
            .unwrap()
            .trim()
            .to_string()
    };
    let current = dc_core::editor::stamp();
    assert_eq!(link(&c), format!("/opt/dev.hx-editor/{current}"));
    let next = "0123456789ab";
    sh(&format!(
        "docker run --rm --mount type=volume,source={v},target=/vol --entrypoint /bin/sh {img} -c 'rm -rf /vol/{next} && cp -a /vol/{current} /vol/{next}'",
        v = dc_core::editor::VOLUME,
        img = dc_core::editor::image_tag()
    ));
    let next_opts = UpOptions {
        root_setup: Some(dc_core::editor::link_script(next)),
        ..opts.clone()
    };
    let c2 = engine::up(&rctx, &spec, &next_opts).expect("up with the next version");
    assert_eq!(c2.id, c.id, "the container was recreated");
    assert_eq!(link(&c2), format!("/opt/dev.hx-editor/{next}"));
    let v = engine::exec_capture(
        &rctx,
        &c2,
        &["/opt/hx-steel/bin/hx".into(), "--version".into()],
    )
    .unwrap();
    assert!(v.contains("helix"), "{v}");
    // Back to this version.
    let c3 = engine::up(&rctx, &spec, &opts).expect("up again");
    assert_eq!(
        (c3.id.as_str(), link(&c3)),
        (c.id.as_str(), format!("/opt/dev.hx-editor/{current}"))
    );
    sh(&format!(
        "docker run --rm --mount type=volume,source={v},target=/vol --entrypoint /bin/sh {img} -c 'rm -rf /vol/{next}'",
        v = dc_core::editor::VOLUME,
        img = dc_core::editor::image_tag()
    ));
    cleanup(&root);
}

#[test]
#[ignore]
fn ssh_agent_forwarding() {
    let root = scratch(
        "agent",
        r#"{ "build": { "dockerfile": "Dockerfile" }, "remoteUser": "dev",
             "postCreateCommand": "ssh-add -l > /tmp/lifecycle-agent 2>&1" }"#,
        Some(
            "FROM debian:bookworm-slim\nRUN apt-get update && apt-get install -y --no-install-recommends openssh-client && rm -rf /var/lib/apt/lists/*\nRUN useradd -m -s /bin/bash -u 1500 dev\nUSER dev\n",
        ),
    );
    cleanup(&root);
    let log = root.join("up.log");
    let ctx = Ctx {
        docker: "docker".into(),
        log: &log,
        step: &|s| eprintln!("step {s}"),
        host_ids: ids(),
    };
    dc_core::editor::ensure(&ctx).expect("editor volume");
    // A host agent of our own with a throwaway key.
    let agent = root.join("agent.sock");
    let key = root.join("key");
    sh(&format!(
        "ssh-agent -a {a} >/dev/null && ssh-keygen -q -t ed25519 -N '' -C dc-live -f {k} && SSH_AUTH_SOCK={a} ssh-add -q {k}",
        a = agent.display(),
        k = key.display()
    ));
    let fingerprint = sh(&format!("ssh-keygen -lf {}.pub", key.display()));
    let fingerprint = fingerprint.split_whitespace().nth(1).unwrap().to_string();
    let opts = dc_core::editor::with_editor(UpOptions {
        ssh_agent: Some(agent.clone()),
        ..Default::default()
    });
    let spec = dc_core::spec::load(
        &root,
        &dc_core::discovery::config_in(&root).unwrap(),
        &|k| std::env::var(k).ok(),
    )
    .unwrap();
    let c = engine::up(&ctx, &spec, &opts).expect("up");
    assert!(
        c.ssh_agent,
        "not forwarded:\n{}",
        std::fs::read_to_string(&log).unwrap()
    );
    assert_eq!(c.env["SSH_AUTH_SOCK"], dc_core::relay::AGENT_SOCK);
    let out = engine::exec_capture(
        &ctx,
        &c,
        &[
            "/bin/sh".into(),
            "-c".into(),
            "cat /tmp/lifecycle-agent; ssh-add -l; ssh-add -l; stat -c '%U %a' $SSH_AUTH_SOCK"
                .into(),
        ],
    )
    .unwrap();
    assert_eq!(out.matches(&fingerprint).count(), 3, "{out}");
    assert!(out.contains("dev 600"), "{out}");
    // Attaching again reuses the running relay.
    let c2 = engine::up(&ctx, &spec, &opts).expect("re-up");
    assert!(c2.ssh_agent);
    sh(&format!(
        "SSH_AUTH_SOCK={} ssh-agent -k >/dev/null 2>&1; pkill -f 'ssh-agent -a {}'",
        agent.display(),
        agent.display()
    ));
    cleanup(&root);
}

#[test]
#[ignore]
fn git_identity_and_credentials() {
    let root = scratch(
        "git",
        r#"{ "build": { "dockerfile": "Dockerfile" }, "remoteUser": "dev" }"#,
        Some(
            "FROM debian:bookworm-slim\nRUN apt-get update && apt-get install -y --no-install-recommends git && rm -rf /var/lib/apt/lists/*\nRUN useradd -m -s /bin/bash -u 1500 dev\nUSER dev\n",
        ),
    );
    cleanup(&root);
    // A host git config of our own (only git reads GIT_CONFIG_GLOBAL, so the
    // other tests running alongside are unaffected).
    let creds = root.join("creds");
    std::fs::write(&creds, "https://me:tok3n@example.invalid\n").unwrap();
    let gitconfig = root.join("gitconfig");
    std::fs::write(
        &gitconfig,
        format!(
            "[user]\n\tname = Live Test\n\temail = live@example.invalid\n[credential]\n\thelper = store --file={}\n",
            creds.display()
        ),
    )
    .unwrap();
    std::env::set_var("GIT_CONFIG_GLOBAL", &gitconfig);
    let log = root.join("up.log");
    let ctx = Ctx {
        docker: "docker".into(),
        log: &log,
        step: &|s| eprintln!("step {s}"),
        host_ids: ids(),
    };
    dc_core::editor::ensure(&ctx).expect("editor volume");
    let opts = dc_core::editor::with_editor(UpOptions {
        git_identity: dc_core::git::host_identity(&root),
        git_credentials: true,
        ..Default::default()
    });
    let spec = dc_core::spec::load(
        &root,
        &dc_core::discovery::config_in(&root).unwrap(),
        &|k| std::env::var(k).ok(),
    )
    .unwrap();
    let c = engine::up(&ctx, &spec, &opts).expect("up");
    assert!(
        c.git_credentials,
        "{}",
        std::fs::read_to_string(&log).unwrap()
    );
    let run = |script: &str| {
        engine::exec_capture(&ctx, &c, &["/bin/sh".into(), "-c".into(), script.into()]).unwrap()
    };
    let out = run("git init -q /tmp/r && cd /tmp/r && git commit -q --allow-empty -m x && git log -1 --format='%an <%ae> / %cn <%ce>'");
    assert_eq!(
        out.trim(),
        "Live Test <live@example.invalid> / Live Test <live@example.invalid>"
    );
    let out = run("printf 'protocol=https\\nhost=example.invalid\\n\\n' | git credential fill");
    assert!(
        out.contains("username=me") && out.contains("password=tok3n"),
        "{out}"
    );
    // Unknown host: the host has nothing and must not prompt; the container's
    // git then prompts itself (disabled here).
    let out = run("printf 'protocol=https\\nhost=other.invalid\\n\\n' | GIT_TERMINAL_PROMPT=0 git credential fill 2>&1; echo rc=$?");
    assert!(
        out.contains("rc=128") && !out.contains("password="),
        "{out}"
    );
    // What the container's git approves is stored by the host's helper.
    run("printf 'protocol=https\\nhost=new.invalid\\nusername=u\\npassword=p\\n\\n' | git credential approve");
    let stored = std::fs::read_to_string(&creds).unwrap();
    assert!(stored.contains("https://u:p@new.invalid"), "{stored}");
    // Opening again doesn't add the helper twice.
    let c2 = engine::up(&ctx, &spec, &opts).expect("re-up");
    assert!(c2.git_credentials);
    let helpers = run("git config --global --get-all credential.helper");
    assert_eq!(helpers.trim(), dc_core::git::HELPER_BIN);
    std::env::remove_var("GIT_CONFIG_GLOBAL");
    cleanup(&root);
}

/// What users read when something goes wrong: plain messages, no commands.
#[test]
#[ignore]
fn failures_read_plainly() {
    let base = PathBuf::from(std::env::var("HOME").unwrap()).join(".cache/dc-core-live/errors");
    std::fs::create_dir_all(&base).unwrap();
    let log = base.join("check.log");
    let ctx_with = |docker: PathBuf| Ctx {
        docker,
        log: &log,
        step: &|_| {},
        host_ids: ids(),
    };
    let plain = |msg: &str| {
        assert!(
            !msg.contains("--filter") && !msg.contains("$ ") && !msg.contains("docker ps"),
            "a command leaked into: {msg}"
        );
    };

    // Docker not installed.
    let e = engine::check_docker(&ctx_with("/nonexistent/docker".into())).unwrap_err();
    assert_eq!(e, dc_core::errors::docker_missing());

    // Docker not running: the CLI can't reach the daemon.
    let down = base.join("docker-down");
    std::fs::write(
        &down,
        "#!/bin/sh\nDOCKER_HOST=unix:///nonexistent.sock exec docker \"$@\"\n",
    )
    .unwrap();
    sh(&format!("chmod +x {}", down.display()));
    let e = engine::check_docker(&ctx_with(down.clone())).unwrap_err();
    assert!(e.starts_with("Docker isn't running."), "{e}");
    let root = scratch("err-down", r#"{ "image": "debian:bookworm-slim" }"#, None);
    let spec = dc_core::spec::load(
        &root,
        &dc_core::discovery::config_in(&root).unwrap(),
        &|k| std::env::var(k).ok(),
    )
    .unwrap();
    let e = engine::find(&ctx_with(down), &spec).unwrap_err();
    assert!(e.starts_with("Docker isn't running."), "{e}");

    // An image that doesn't exist.
    let root = scratch(
        "err-pull",
        r#"{ "image": "dchx-does-not-exist/nope:latest" }"#,
        None,
    );
    cleanup(&root);
    let e = up(&root, &UpOptions::default()).unwrap_err();
    plain(&e);
    assert!(e.starts_with("The image couldn't be pulled"), "{e}");

    // A failing Dockerfile step.
    let root = scratch(
        "err-build",
        r#"{ "build": { "dockerfile": "Dockerfile" } }"#,
        Some("FROM debian:bookworm-slim\nRUN echo hi && false\n"),
    );
    cleanup(&root);
    let e = up(&root, &UpOptions::default()).unwrap_err();
    plain(&e);
    assert_eq!(
        e,
        "Building the image failed: the step `echo hi && false` failed (exit code 1)"
    );

    // A failing lifecycle command: its own last words.
    let root = scratch(
        "err-life",
        r#"{ "image": "debian:bookworm-slim",
             "postCreateCommand": "echo some output; echo 'npm ERR! missing script: setup' >&2; exit 3" }"#,
        None,
    );
    cleanup(&root);
    let e = up(&root, &UpOptions::default()).unwrap_err();
    plain(&e);
    assert_eq!(
        e,
        "postCreateCommand failed: npm ERR! missing script: setup"
    );
    cleanup(&root);

    // Docker Desktop: a folder it doesn't share.
    if sh("docker info --format '{{.OperatingSystem}}'").contains("Docker Desktop") {
        let root = PathBuf::from("/tmp/dc-core-live-unshared");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".devcontainer")).unwrap();
        std::fs::write(
            root.join(".devcontainer/devcontainer.json"),
            r#"{ "image": "debian:bookworm-slim" }"#,
        )
        .unwrap();
        cleanup(&root);
        let e = up(&root, &UpOptions::default()).unwrap_err();
        plain(&e);
        assert!(e.starts_with("Docker can't access this folder"), "{e}");
        cleanup(&root);
        let _ = std::fs::remove_dir_all(&root);
    }
}
