//! Git in the container: the host's identity, and HTTPS credentials answered
//! by the host's git.
//!
//! Identity goes in as GIT_AUTHOR_*/GIT_COMMITTER_* (every git version honours
//! them; nothing is written to the container's config). Credentials: the
//! container's git gets the helper `dc-git-credential`, which sends each
//! request over the relay (relay.rs) to `handle_credential` here, which runs
//! the host's `git credential` with its own helpers (cache, store, a keyring).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::engine::{exec_capture, Container, Ctx};

/// The credential socket in the container.
pub const CREDENTIAL_SOCK: &str = "/tmp/dev.hx-git-credential/sock";

/// The credential helper in the editor volume.
pub const HELPER_BIN: &str = "/opt/hx-steel/bin/dc-git-credential";

/// The host's user.name / user.email as git resolves them in `root` (so
/// includeIf and repository settings count), as identity env vars.
pub fn host_identity(root: &Path) -> BTreeMap<String, String> {
    let get = |key: &str| -> Option<String> {
        let o = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["config", "--get", key])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let v = String::from_utf8_lossy(&o.stdout).trim().to_string();
        (o.status.success() && !v.is_empty()).then_some(v)
    };
    let mut env = BTreeMap::new();
    for (key, vars) in [
        ("user.name", ["GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME"]),
        ("user.email", ["GIT_AUTHOR_EMAIL", "GIT_COMMITTER_EMAIL"]),
    ] {
        if let Some(v) = get(key) {
            for var in vars {
                env.insert(var.to_string(), v.clone());
            }
        }
    }
    env
}

/// Request: the helper operation on one line, then git's `key=value` lines,
/// then an empty line. Answer (for `get`): the host's `key=value` lines.
pub fn encode_request(op: &str, input: &str) -> String {
    let mut s = format!("{op}\n");
    for line in input.lines().filter(|l| !l.is_empty()) {
        s.push_str(line);
        s.push('\n');
    }
    s.push('\n');
    s
}

/// Read one request: (operation, input).
fn read_request(r: &mut impl BufRead) -> Option<(String, String)> {
    let mut op = String::new();
    r.read_line(&mut op).ok()?;
    let mut input = String::new();
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).ok()? == 0 || line == "\n" {
            break;
        }
        input.push_str(&line);
    }
    Some((op.trim().to_string(), input))
}

/// The host's `git credential` for a helper operation. Never prompts: a
/// prompt would land in the host editor's terminal, or pop up on the host
/// for a request made in the container. With nothing stored, the
/// container's git asks in its own terminal, and the answer it then stores
/// goes to the host.
fn host_git_credential(
    op: &str,
    input: &str,
    cwd: &Path,
    env: &[(&str, &Path)],
) -> Option<Vec<u8>> {
    let sub = match op {
        "get" => "fill",
        "store" => "approve",
        "erase" => "reject",
        _ => return None,
    };
    let mut child = Command::new("git")
        .args(["credential", sub])
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        // Empty, not unset: git then skips core.askPass and SSH_ASKPASS too.
        .env("GIT_ASKPASS", "")
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(input.as_bytes()).ok()?;
    let out = child.wait_with_output().ok()?;
    (out.status.success() && sub == "fill").then_some(out.stdout)
}

/// Serve one request from the container (host end of a relayed connection).
pub fn handle_credential(stream: UnixStream, cwd: PathBuf) {
    serve_request(stream, &cwd, &[]);
}

fn serve_request(stream: UnixStream, cwd: &Path, env: &[(&str, &Path)]) {
    let Ok(reader) = stream.try_clone() else {
        return;
    };
    let Some((op, input)) = read_request(&mut BufReader::new(reader)) else {
        return;
    };
    if let Some(answer) = host_git_credential(&op, &input, cwd, env) {
        let mut stream = stream;
        let _ = stream.write_all(&answer);
    }
}

/// Container side (`dc-git-credential <op>`): pass git's request to the host
/// and its answer back. Without a host to ask, answer nothing, so git goes on
/// to its other helpers or its prompt.
pub fn helper(op: &str, mut input: impl Read, mut output: impl Write) -> std::io::Result<()> {
    let mut req = String::new();
    input.read_to_string(&mut req)?;
    let Ok(mut s) = UnixStream::connect(CREDENTIAL_SOCK) else {
        return Ok(());
    };
    s.write_all(encode_request(op, &req).as_bytes())?;
    let mut answer = Vec::new();
    s.read_to_end(&mut answer)?;
    output.write_all(&answer)
}

/// Serve CREDENTIAL_SOCK in `c` and make the remote user's git use the
/// helper (added once to its global config, after any helpers it has).
pub fn forward_credentials(ctx: &Ctx, c: &Container, root: &Path) -> Result<(), String> {
    let root = root.to_path_buf();
    crate::relay::forward(
        ctx,
        c,
        CREDENTIAL_SOCK,
        crate::relay::dial_handler(move |s| handle_credential(s, root.clone())),
    )?;
    let script = format!(
        "command -v git >/dev/null 2>&1 || {{ echo no-git; exit 0; }}; \
         git config --global --get-all credential.helper 2>/dev/null | grep -qxF '{HELPER_BIN}' \
         || git config --global --add credential.helper '{HELPER_BIN}'"
    );
    let out = exec_capture(ctx, c, &["/bin/sh".into(), "-c".into(), script])?;
    if out.contains("no-git") {
        return Err("git is not installed in the container".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip() {
        let req = encode_request("get", "protocol=https\nhost=github.com\n\n");
        assert_eq!(req, "get\nprotocol=https\nhost=github.com\n\n");
        let mut r = BufReader::new(req.as_bytes());
        assert_eq!(
            read_request(&mut r),
            Some((
                "get".to_string(),
                "protocol=https\nhost=github.com\n".to_string()
            ))
        );
        assert_eq!(encode_request("erase", ""), "erase\n\n");
    }

    #[test]
    fn unknown_operations_are_ignored() {
        assert_eq!(
            host_git_credential("capabilities", "", Path::new("/"), &[]),
            None
        );
    }

    /// The host's git answers from its own helper (here a store file), and
    /// stores what the container's git approves.
    #[test]
    fn host_answers_from_its_helpers() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let creds = home.join("creds");
        // An askpass program that would put up a prompt on the host.
        let asked = home.join("asked");
        let askpass = home.join("askpass");
        std::fs::write(
            &askpass,
            format!("#!/bin/sh\ntouch {}\necho x\n", asked.display()),
        )
        .unwrap();
        std::fs::set_permissions(
            &askpass,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        std::fs::write(
            home.join(".gitconfig"),
            format!(
                "[credential]\n\thelper = store --file={}\n[core]\n\taskPass = {}\n",
                creds.display(),
                askpass.display()
            ),
        )
        .unwrap();
        std::fs::write(&creds, "https://me:tok3n@example.com\n").unwrap();
        let ask = |op: &str, input: &str| -> String {
            let (mut ours, theirs) = UnixStream::pair().unwrap();
            let home = home.clone();
            let t = std::thread::spawn(move || {
                serve_request(
                    theirs,
                    &home,
                    &[("HOME", &home), ("GIT_CONFIG_NOSYSTEM", Path::new("1"))],
                )
            });
            ours.write_all(encode_request(op, input).as_bytes())
                .unwrap();
            let mut answer = String::new();
            ours.read_to_string(&mut answer).unwrap();
            t.join().unwrap();
            answer
        };
        let answer = ask("get", "protocol=https\nhost=example.com\n");
        assert!(answer.contains("username=me"), "{answer}");
        assert!(answer.contains("password=tok3n"), "{answer}");
        // Unknown host: no answer, and no prompt (not even core.askPass).
        assert_eq!(ask("get", "protocol=https\nhost=other.example\n"), "");
        assert!(!asked.exists(), "the host's askpass ran");
        // store → the host's helper keeps it.
        assert_eq!(
            ask(
                "store",
                "protocol=https\nhost=new.example\nusername=u\npassword=p\n"
            ),
            ""
        );
        let stored = std::fs::read_to_string(&creds).unwrap();
        assert!(stored.contains("https://u:p@new.example"), "{stored}");
    }
}
