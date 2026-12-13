//! Error messages for people: what failed and, when they can fix it, how.
//! The commands and their full output go to the log, not into messages.

use std::process::ExitStatus;

/// Docker problems the user can fix: any of these phrases in the docker
/// CLI's output (lowercased), and what to tell them.
const PROBLEMS: &[(&[&str], &str)] = &[
    (
        &["permission denied while trying to connect to the docker"],
        "You don't have permission to use Docker. Add your user to the docker group \
         (then log in again), or use Docker Desktop.",
    ),
    (
        &[
            "cannot connect to the docker daemon",
            "failed to connect to the docker api",
            "is the docker daemon running",
            "error during connect",
        ],
        "Docker isn't running. Start Docker Desktop (or the Docker service) and try again.",
    ),
    (
        &[
            "mounts denied",
            "is not shared from the host",
            "bind source path does not exist",
        ],
        "Docker can't access this folder. With Docker Desktop, share it under Settings > \
         Resources > File sharing, or move the project into your home folder.",
    ),
    (
        &["no space left on device"],
        "Docker is out of disk space. Free some with `docker system prune`, then try again.",
    ),
    (
        &[
            "pull access denied",
            "manifest unknown",
            "repository does not exist",
        ],
        "The image couldn't be pulled: it doesn't exist, or it needs `docker login`.",
    ),
    (
        &[
            "tls handshake timeout",
            "temporary failure in name resolution",
            "no such host",
            "network is unreachable",
        ],
        "Docker couldn't reach the network. Check your connection and try again.",
    ),
];

const DOCKER_MISSING: &str =
    "Docker isn't installed, or `docker` isn't on your PATH (set DOCKER to its path).";

/// A plain explanation of a Docker problem the user can fix, recognised in
/// the docker CLI's output.
pub fn docker_problem(output: &str) -> Option<String> {
    let o = output.to_ascii_lowercase();
    PROBLEMS
        .iter()
        .find(|(phrases, _)| phrases.iter().any(|p| o.contains(p)))
        .map(|(_, msg)| msg.to_string())
}

/// When the docker program itself can't be started.
pub fn docker_missing() -> String {
    DOCKER_MISSING.into()
}

/// "<what> failed: <why>", or `why` alone when it already explains the
/// problem and what to do (a Docker problem).
pub fn context(what: &str, why: String) -> String {
    let explained = why == DOCKER_MISSING || PROBLEMS.iter().any(|(_, msg)| why == *msg);
    if explained {
        why
    } else {
        format!("{what} failed: {why}")
    }
}

/// One line of docker output without the prefixes that only add noise.
pub fn tidy(line: &str) -> String {
    let mut s = line.trim();
    // The prefixes can stack ("docker: Error response from daemon: ...").
    loop {
        let before = s;
        for p in [
            "docker: ",
            "Error response from daemon: ",
            "ERROR: ",
            "Error: ",
            "error: ",
            "failed to build: ",
            "failed to solve: ",
        ] {
            s = s.strip_prefix(p).unwrap_or(s).trim_start();
        }
        if s == before {
            break;
        }
    }
    // A failed Dockerfile step: name the step, not the shell that ran it.
    if let Some(rest) = s.strip_prefix("process \"") {
        if let Some((step, tail)) = rest.split_once("\" did not complete successfully") {
            let step = step.strip_prefix("/bin/sh -c ").unwrap_or(step);
            let code = tail
                .rsplit_once("exit code: ")
                .map(|(_, c)| format!(" (exit code {})", c.trim()))
                .unwrap_or_default();
            return shorten(&format!("the step `{step}` failed{code}"));
        }
    }
    shorten(s)
}

fn shorten(s: &str) -> String {
    const MAX: usize = 200;
    if s.chars().count() > MAX {
        s.chars().take(MAX).collect::<String>() + "…"
    } else {
        s.to_string()
    }
}

/// The most useful line of a failed command's output: the last `error:`
/// line, else the last `ERROR` line, else the last line (but docker's
/// "Run 'docker run --help'" footer).
pub fn failure_reason(output: &str) -> Option<String> {
    let lines = || {
        output
            .lines()
            .rev()
            .filter(|l| !l.trim().is_empty() && !l.contains("--help' for more information"))
    };
    let line = lines()
        .find(|l| {
            l.contains("Error:") || l.contains("error:") || l.contains("Error response from daemon")
        })
        .or_else(|| lines().find(|l| l.contains("ERROR")))
        .or_else(|| lines().next())?;
    let s = tidy(line);
    (!s.is_empty()).then_some(s)
}

/// Why a command failed, from its own output and exit status.
pub fn reason(output: &str, status: ExitStatus) -> String {
    docker_problem(output)
        .or_else(|| failure_reason(output))
        .unwrap_or_else(|| match status.code() {
            Some(c) => format!("it exited with code {c}"),
            None => "it was stopped".into(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_docker_problems() {
        for (out, want) in [
            (
                "failed to connect to the docker API at unix:///home/me/.docker/desktop/docker.sock; check if the path is correct and if the daemon is running: dial unix ...: connect: no such file or directory",
                "Docker isn't running",
            ),
            (
                "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
                "Docker isn't running",
            ),
            (
                "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock",
                "permission to use Docker",
            ),
            (
                "docker: Error response from daemon: mounts denied: \nThe path /tmp/x is not shared from the host and is not known to Docker.",
                "can't access this folder",
            ),
            (
                "docker: Error response from daemon: invalid mount config for type \"bind\": bind source path does not exist: /tmp/x\n\nRun 'docker run --help' for more information",
                "can't access this folder",
            ),
            (
                "Error response from daemon: pull access denied for nope/nope, repository does not exist or may require 'docker login'",
                "couldn't be pulled",
            ),
            ("write /var/lib/docker/x: no space left on device", "out of disk space"),
        ] {
            let got = docker_problem(out).unwrap_or_default();
            assert!(got.contains(want), "{out}\n=> {got}");
        }
        assert_eq!(docker_problem("npm ERR! missing script: setup"), None);
    }

    #[test]
    fn context_leaves_docker_problems_alone() {
        let down = docker_problem("Is the docker daemon running?").unwrap();
        assert_eq!(context("Starting the container", down.clone()), down);
        assert_eq!(context("Building", docker_missing()), docker_missing());
        assert_eq!(
            context("Starting the container", "it exited with code 1".into()),
            "Starting the container failed: it exited with code 1"
        );
    }

    #[test]
    fn reasons_are_short_and_plain() {
        assert_eq!(
            failure_reason("#9 0.2 hi\nERROR: failed to build: failed to solve: process \"/bin/sh -c apt-get install -y nope\" did not complete successfully: exit code: 100\n"),
            Some("the step `apt-get install -y nope` failed (exit code 100)".into())
        );
        assert_eq!(
            failure_reason("building\nERROR: failed to solve: dockerfile parse error on line 3: unknown instruction: RUNX\n"),
            Some("dockerfile parse error on line 3: unknown instruction: RUNX".into())
        );
        // No error line: the last line says most.
        assert_eq!(
            failure_reason("> setup\nnpm ERR! Missing script: \"setup\"\n\n"),
            Some("npm ERR! Missing script: \"setup\"".into())
        );
        assert_eq!(
            failure_reason("x\nerror: the editor volume has no /v\n"),
            Some("the editor volume has no /v".into())
        );
        assert_eq!(
            failure_reason("docker: Error response from daemon: conflict: name in use\n\nRun 'docker run --help' for more information\n"),
            Some("conflict: name in use".into())
        );
        assert_eq!(failure_reason("\n\n"), None);
    }
}
