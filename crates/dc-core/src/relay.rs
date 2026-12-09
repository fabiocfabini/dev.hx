//! Host services in the container over a `docker exec` stream: the SSH
//! agent, and git credentials (see git.rs).
//!
//! In the container, `dc-relay` (in the editor volume) listens on a Unix
//! socket as the remote user. Each connection to it is carried as frames over
//! the exec's stdin/stdout to the host side, which dials the service for it
//! (for the agent: the host's `$SSH_AUTH_SOCK`). Only the docker CLI's stdio
//! crosses, so this works with any engine (Docker Desktop's VM included) and
//! needs no mount.
//!
//! Frame: kind (u8), connection id (u32 BE), length (u32 BE), payload.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::engine::{exec_args, Container, Ctx};

/// `SSH_AUTH_SOCK` inside the container.
pub const AGENT_SOCK: &str = "/tmp/dev.hx-ssh-agent/agent.sock";

/// The relay binary in the editor volume.
pub const RELAY_BIN: &str = "/opt/hx-steel/bin/dc-relay";

/// Opens a host-side stream for one connection made in the container.
pub type Dial = Arc<dyn Fn() -> io::Result<UnixStream> + Send + Sync>;

const READY: u8 = 0;
const OPEN: u8 = 1;
const DATA: u8 = 2;
const CLOSE: u8 = 3;

const MAX_PAYLOAD: usize = 1 << 20;

fn write_frame(w: &Mutex<impl Write>, kind: u8, id: u32, data: &[u8]) -> io::Result<()> {
    let mut frame = Vec::with_capacity(9 + data.len());
    frame.push(kind);
    frame.extend_from_slice(&id.to_be_bytes());
    frame.extend_from_slice(&(data.len() as u32).to_be_bytes());
    frame.extend_from_slice(data);
    let mut w = w.lock().unwrap();
    w.write_all(&frame)?;
    w.flush()
}

/// The next frame; None at a clean end of stream.
fn read_frame(r: &mut impl Read) -> io::Result<Option<(u8, u32, Vec<u8>)>> {
    let mut head = [0u8; 9];
    match r.read_exact(&mut head) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let id = u32::from_be_bytes(head[1..5].try_into().unwrap());
    let len = u32::from_be_bytes(head[5..9].try_into().unwrap()) as usize;
    if len > MAX_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut data = vec![0u8; len];
    r.read_exact(&mut data)?;
    Ok(Some((head[0], id, data)))
}

type Conns = Arc<Mutex<HashMap<u32, UnixStream>>>;

/// Copy `stream` into DATA frames for `id` until it ends, then send CLOSE.
fn pump_out<W: Write + Send + 'static>(
    stream: UnixStream,
    id: u32,
    out: Arc<Mutex<W>>,
    conns: Conns,
) {
    std::thread::spawn(move || {
        let mut stream = stream;
        let mut buf = [0u8; 16 * 1024];
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if write_frame(&out, DATA, id, &buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        if conns.lock().unwrap().remove(&id).is_some() {
            let _ = write_frame(&out, CLOSE, id, &[]);
        }
    });
}

/// Apply DATA/CLOSE frames from `input` to `conns`; OPEN goes to `on_open`.
/// Returns at the end of `input`.
fn dispatch(input: &mut impl Read, conns: &Conns, mut on_open: impl FnMut(u32)) -> io::Result<()> {
    while let Some((kind, id, data)) = read_frame(input)? {
        match kind {
            OPEN => on_open(id),
            DATA => {
                let stream = conns
                    .lock()
                    .unwrap()
                    .get(&id)
                    .and_then(|s| s.try_clone().ok());
                if let Some(mut s) = stream {
                    if s.write_all(&data).is_err() {
                        conns.lock().unwrap().remove(&id);
                        let _ = s.shutdown(Shutdown::Both);
                    }
                }
            }
            CLOSE => {
                if let Some(s) = conns.lock().unwrap().remove(&id) {
                    let _ = s.shutdown(Shutdown::Both);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Bind the relay's socket at `path` (its directory private to this user).
/// Ok(None): a live relay already serves `path`.
fn bind(path: &Path) -> io::Result<Option<UnixListener>> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    if path.exists() {
        if UnixStream::connect(path).is_ok() {
            return Ok(None);
        }
        std::fs::remove_file(path)?;
    }
    let l = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(Some(l))
}

/// Container side: listen at `path`, carry connections over `input`/`output`
/// until `input` ends.
pub fn serve<R: Read, W: Write + Send + 'static>(
    path: &Path,
    mut input: R,
    output: W,
) -> io::Result<()> {
    let out = Arc::new(Mutex::new(output));
    let Some(listener) = bind(path)? else {
        // Another relay serves this socket: report ready and step aside.
        return write_frame(&out, READY, 0, &[]);
    };
    write_frame(&out, READY, 0, &[])?;
    let conns: Conns = Arc::default();
    {
        let (out, conns) = (out.clone(), conns.clone());
        std::thread::spawn(move || {
            let mut next = 1u32;
            for stream in listener.incoming().flatten() {
                let id = next;
                next = next.wrapping_add(1).max(1);
                let Ok(reader) = stream.try_clone() else {
                    continue;
                };
                conns.lock().unwrap().insert(id, stream);
                if write_frame(&out, OPEN, id, &[]).is_err() {
                    break;
                }
                pump_out(reader, id, out.clone(), conns.clone());
            }
        });
    }
    let result = dispatch(&mut input, &conns, |_| {});
    let _ = std::fs::remove_file(path);
    result
}

/// Host side: wait for READY on `input`, then `dial` for each OPEN.
/// Runs in the background; Err if the relay doesn't report ready.
fn connect<R: Read + Send + 'static, W: Write + Send + 'static>(
    mut input: R,
    output: W,
    dial: Dial,
) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let ready = matches!(read_frame(&mut input), Ok(Some((READY, _, _))));
        let _ = tx.send(ready);
        if !ready {
            return;
        }
        let out = Arc::new(Mutex::new(output));
        let conns: Conns = Arc::default();
        let _ = dispatch(&mut input, &conns.clone(), |id| match dial() {
            Ok(s) => match s.try_clone() {
                Ok(reader) => {
                    conns.lock().unwrap().insert(id, s);
                    pump_out(reader, id, out.clone(), conns.clone());
                }
                Err(_) => {
                    let _ = write_frame(&out, CLOSE, id, &[]);
                }
            },
            Err(_) => {
                let _ = write_frame(&out, CLOSE, id, &[]);
            }
        });
    });
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(true) => Ok(()),
        Ok(false) => Err("the relay in the container did not start (see the log)".into()),
        Err(_) => Err("the relay in the container did not answer".into()),
    }
}

/// Relays started by this process, by container id and socket.
static RELAYS: Mutex<Vec<(String, String, Child)>> = Mutex::new(Vec::new());

/// Serve `sock` in container `c`, each connection to it going to `dial`.
/// Reuses this process's relay for `c` and `sock` while it runs.
pub fn forward(ctx: &Ctx, c: &Container, sock: &str, dial: Dial) -> Result<(), String> {
    let mut relays = RELAYS.lock().unwrap();
    relays.retain_mut(|(_, _, child)| matches!(child.try_wait(), Ok(None)));
    if relays.iter().any(|(id, s, _)| *id == c.id && s == sock) {
        return Ok(());
    }
    let log = std::fs::File::options()
        .create(true)
        .append(true)
        .open(ctx.log)
        .map_err(|e| e.to_string())?;
    let argv = [RELAY_BIN.to_string(), sock.to_string()];
    let mut cmd = Command::new(&ctx.docker);
    cmd.arg("exec")
        .args(exec_args(c, false, &Default::default(), &argv))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot run docker exec: {e}"))?;
    let (stdin, stdout): (ChildStdin, _) =
        (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    if let Err(e) = connect(stdout, stdin, dial) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    relays.push((c.id.clone(), sock.to_string(), child));
    Ok(())
}

/// Forward the host's SSH agent at `agent` into `c`, at AGENT_SOCK.
pub fn forward_agent(ctx: &Ctx, c: &Container, agent: &Path) -> Result<(), String> {
    let agent = agent.to_path_buf();
    forward(
        ctx,
        c,
        AGENT_SOCK,
        Arc::new(move || UnixStream::connect(&agent)),
    )
}

/// Dial that serves each connection in-process: `handle` gets the host end.
pub fn dial_handler(handle: impl Fn(UnixStream) + Send + Sync + 'static) -> Dial {
    let handle = Arc::new(handle);
    Arc::new(move || {
        let (ours, theirs) = UnixStream::pair()?;
        let handle = handle.clone();
        std::thread::spawn(move || handle(theirs));
        Ok(ours)
    })
}

/// The host's agent socket, if it has a usable one.
pub fn host_agent() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os("SSH_AUTH_SOCK").filter(|v| !v.is_empty())?);
    UnixStream::connect(&p).is_ok().then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake agent that answers each message with it reversed.
    fn fake_agent(path: &Path) {
        let l = UnixListener::bind(path).unwrap();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut s = s;
                    let mut buf = [0u8; 64];
                    while let Ok(n) = s.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        let mut r = buf[..n].to_vec();
                        r.reverse();
                        if s.write_all(&r).is_err() {
                            break;
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn frames_round_trip() {
        let buf = Mutex::new(Vec::new());
        write_frame(&buf, DATA, 7, b"abc").unwrap();
        write_frame(&buf, CLOSE, 7, b"").unwrap();
        let bytes = buf.into_inner().unwrap();
        let mut r = bytes.as_slice();
        assert_eq!(
            read_frame(&mut r).unwrap(),
            Some((DATA, 7, b"abc".to_vec()))
        );
        assert_eq!(read_frame(&mut r).unwrap(), Some((CLOSE, 7, vec![])));
        assert_eq!(read_frame(&mut r).unwrap(), None);
    }

    #[test]
    fn relays_connections_to_the_agent() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("agent");
        fake_agent(&agent);
        let sock = dir.path().join("relay/agent.sock");
        // relay → host and host → relay channels.
        let (up_w, up_r) = UnixStream::pair().unwrap();
        let (down_w, down_r) = UnixStream::pair().unwrap();
        {
            let sock = sock.clone();
            std::thread::spawn(move || serve(&sock, down_r, up_w).unwrap());
        }
        connect(up_r, down_w, Arc::new(move || UnixStream::connect(&agent))).unwrap();
        let mode = std::fs::metadata(&sock).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // Two clients at once, each gets its own answers.
        let mut a = UnixStream::connect(&sock).unwrap();
        let mut b = UnixStream::connect(&sock).unwrap();
        a.write_all(b"hello").unwrap();
        b.write_all(b"xyz").unwrap();
        let mut buf = [0u8; 5];
        a.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"olleh");
        let mut buf = [0u8; 3];
        b.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"zyx");
        // A second relay for the same socket steps aside.
        let (w, mut r) = UnixStream::pair().unwrap();
        serve(&sock, io::empty(), w).unwrap();
        assert!(matches!(read_frame(&mut r), Ok(Some((READY, _, _)))));
    }

    #[test]
    fn missing_agent_closes_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("relay/agent.sock");
        let (up_w, up_r) = UnixStream::pair().unwrap();
        let (down_w, down_r) = UnixStream::pair().unwrap();
        {
            let sock = sock.clone();
            std::thread::spawn(move || serve(&sock, down_r, up_w).unwrap());
        }
        let nope = dir.path().join("nope");
        connect(up_r, down_w, Arc::new(move || UnixStream::connect(&nope))).unwrap();
        let mut c = UnixStream::connect(&sock).unwrap();
        let mut buf = Vec::new();
        assert_eq!(c.read_to_end(&mut buf).unwrap(), 0);
    }
}
