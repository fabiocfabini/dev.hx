//! devcontainer.hx native module: the container engine (dc-core) and a PTY
//! plus VT100 screen that a Steel component draws inside Helix. Exposed to Scheme as
//! `devcontainer-hx/native` via `#%require-dylib "libdc_native"`.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use abi_stable::std_types::RString;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use steel::rvals::Custom;
use steel::steel_vm::ffi::{FFIModule, FFIValue, RegisterFFIFn};

pub mod engine_ffi;
pub mod keys;
pub mod mouse;

steel::declare_module!(create_module);

fn create_module() -> FFIModule {
    let mut module = FFIModule::new("devcontainer-hx/native");
    module
        .register_fn("term-spawn", Term::spawn)
        .register_fn("term-key!", Term::key)
        .register_fn("term-mouse!", Term::mouse)
        .register_fn("term-take-request!", Term::take_request)
        .register_fn("dc-request-host!", host_request)
        .register_fn("term-paste!", Term::paste)
        .register_fn("term-resize!", Term::resize)
        .register_fn("term-take-dirty!", Term::take_dirty)
        .register_fn("term-exit-code", Term::exit_code)
        .register_fn("term-cursor", Term::cursor)
        .register_fn("term-runs", Term::runs)
        .register_fn("term-kill!", Term::kill)
        .register_fn("dc-find-root", engine_ffi::find_root)
        .register_fn("dc-config-file", engine_ffi::config_file)
        .register_fn("dc-trusted?", engine_ffi::trusted)
        .register_fn("dc-trust!", engine_ffi::trust)
        .register_fn("dc-state", engine_ffi::container_state)
        .register_fn("dc-log-path", |root: String| engine_ffi::log_path(&root))
        .register_fn("dc-start", engine_ffi::start)
        .register_fn("dc-job-step", engine_ffi::Job::step)
        .register_fn("dc-job-done?", engine_ffi::Job::is_done)
        .register_fn("dc-job-error", engine_ffi::Job::error)
        .register_fn("dc-job-config-changed?", engine_ffi::Job::config_changed)
        .register_fn("dc-job-editor-argv", engine_ffi::Job::editor_argv)
        .register_fn("dc-job-shell-argv", engine_ffi::Job::shell_argv)
        .register_fn("dc-job-ssh-agent", engine_ffi::Job::ssh_agent)
        .register_fn("dc-set-ssh-agent!", engine_ffi::set_ssh_agent)
        .register_fn("dc-job-git", engine_ffi::Job::git)
        .register_fn("dc-set-git-credentials!", engine_ffi::set_git_credentials)
        .register_fn("dc-set-keymap-prefix!", engine_ffi::set_keymap_prefix)
        .register_fn(
            "dc-set-container-exclude!",
            engine_ffi::set_container_exclude,
        )
        .register_fn(
            "dc-set-container-grammars!",
            engine_ffi::set_container_grammars,
        );
    module
}

/// `(dc-request-host! name)`, used by the editor inside the container: ask
/// the host editor drawing this terminal for `name` (e.g. "shell"). Writes a
/// private OSC to the controlling terminal; other terminals ignore it.
fn host_request(name: String) -> bool {
    std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/tty")
        .and_then(|mut tty| {
            let mut msg = queries::PREFIX.to_vec();
            msg.extend_from_slice(name.as_bytes());
            msg.push(0x07);
            tty.write_all(&msg)?;
            tty.flush()
        })
        .is_ok()
}

struct State {
    parser: vt100::Parser,
    writer: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
    dirty: bool,
    exit: Option<i32>,
    /// Set by the waiter; the reader keeps draining until EOF.
    eof: bool,
    /// Requests the inner program sent to the host (see `host_request`).
    requests: Vec<String>,
    /// Partial host request left at the end of the last read.
    osc_carry: Vec<u8>,
}

#[derive(Clone)]
pub struct Term(Arc<Mutex<State>>);

impl Custom for Term {}

impl Term {
    /// `(term-spawn (list "prog" "arg" ...) rows cols)`, in Helix's
    /// current directory.
    fn spawn(argv: Vec<String>, rows: usize, cols: usize) -> Result<Term, String> {
        Self::spawn_in(argv, rows, cols, std::env::current_dir().ok())
    }

    fn spawn_in(
        argv: Vec<String>,
        rows: usize,
        cols: usize,
        cwd: Option<std::path::PathBuf>,
    ) -> Result<Term, String> {
        let (prog, args) = argv.split_first().ok_or("empty command")?;
        let size = PtySize {
            rows: rows.max(1) as u16,
            cols: cols.max(1) as u16,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = native_pty_system()
            .openpty(size)
            .map_err(|e| format!("openpty: {e}"))?;
        let path = std::env::var_os("PATH");
        let program = resolve_program(prog, path.as_deref())
            .ok_or_else(|| format!("`{prog}` wasn't found on your PATH"))?;
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        if let Some(cwd) = cwd {
            cmd.cwd(cwd);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("spawn {prog}: {e}"))?;
        drop(pair.slave);
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("pty reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("pty writer: {e}"))?;
        let killer = child.clone_killer();
        let state = Arc::new(Mutex::new(State {
            parser: vt100::Parser::new(size.rows, size.cols, 2000),
            writer,
            master: pair.master,
            killer,
            dirty: true,
            exit: None,
            eof: false,
            requests: Vec::new(),
            osc_carry: Vec::new(),
        }));

        let st = state.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 65536];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut s = st.lock().unwrap();
                        let mut carry = std::mem::take(&mut s.osc_carry);
                        let reqs = queries::host_requests(&mut carry, &buf[..n]);
                        s.osc_carry = carry;
                        s.requests.extend(reqs);
                        let replies = queries::process(&mut s.parser, &buf[..n]);
                        if !replies.is_empty() {
                            let _ = s.writer.write_all(&replies);
                            let _ = s.writer.flush();
                        }
                        s.dirty = true;
                    }
                }
            }
            let mut s = st.lock().unwrap();
            s.eof = true;
            s.dirty = true;
        });

        let st = state.clone();
        std::thread::spawn(move || {
            let code = wait_code(&mut *child);
            let mut s = st.lock().unwrap();
            s.exit = Some(code);
            s.dirty = true;
        });

        Ok(Term(state))
    }

    /// `(term-key! t name char mods)`: name is "char", "enter", "f5", ...;
    /// mods are Helix's KeyModifiers bits.
    fn key(&self, name: String, ch: String, mods: isize) -> bool {
        let mut s = self.0.lock().unwrap();
        let app_cursor = s.parser.screen().application_cursor();
        let bytes = keys::encode(&name, ch.chars().next(), mods as u8, app_cursor);
        if bytes.is_empty() {
            return false;
        }
        s.writer.write_all(&bytes).is_ok() && s.writer.flush().is_ok()
    }

    /// `(term-mouse! t kind row col mods)`: kind as Helix's `event-mouse-kind`,
    /// row/col 0-based inside the terminal. #f when the program didn't ask
    /// for mouse reports (or not for this kind).
    fn mouse(&self, kind: isize, row: isize, col: isize, mods: isize) -> bool {
        let mut s = self.0.lock().unwrap();
        let screen = s.parser.screen();
        let bytes = mouse::encode(
            kind as u8,
            row.max(0) as u16,
            col.max(0) as u16,
            mods as u8,
            screen.mouse_protocol_mode(),
            screen.mouse_protocol_encoding(),
        );
        if bytes.is_empty() {
            return false;
        }
        s.writer.write_all(&bytes).is_ok() && s.writer.flush().is_ok()
    }

    /// `(term-take-request! t)`: the oldest pending host request, or #f.
    fn take_request(&self) -> Option<String> {
        let mut s = self.0.lock().unwrap();
        if s.requests.is_empty() {
            None
        } else {
            Some(s.requests.remove(0))
        }
    }

    fn paste(&self, text: String) -> bool {
        let mut s = self.0.lock().unwrap();
        let bracketed = s.parser.screen().bracketed_paste();
        let mut out = Vec::new();
        if bracketed {
            out.extend_from_slice(b"\x1b[200~");
        }
        out.extend_from_slice(text.replace("\r\n", "\r").replace('\n', "\r").as_bytes());
        if bracketed {
            out.extend_from_slice(b"\x1b[201~");
        }
        s.writer.write_all(&out).is_ok() && s.writer.flush().is_ok()
    }

    fn resize(&self, rows: usize, cols: usize) {
        let mut s = self.0.lock().unwrap();
        let (rows, cols) = (rows.max(1) as u16, cols.max(1) as u16);
        if s.parser.screen().size() == (rows, cols) {
            return;
        }
        s.parser.set_size(rows, cols);
        let _ = s.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
        s.dirty = true;
    }

    fn take_dirty(&self) -> bool {
        let mut s = self.0.lock().unwrap();
        std::mem::replace(&mut s.dirty, false)
    }

    /// Exit code once the program has exited and its output is drained.
    fn exit_code(&self) -> Option<isize> {
        let s = self.0.lock().unwrap();
        match (s.exit, s.eof) {
            (Some(c), true) => Some(c as isize),
            _ => None,
        }
    }

    fn kill(&self) {
        let _ = self.0.lock().unwrap().killer.kill();
    }

    /// `#(row col visible?)`
    fn cursor(&self) -> Vec<FFIValue> {
        let s = self.0.lock().unwrap();
        let screen = s.parser.screen();
        let (r, c) = screen.cursor_position();
        vec![
            FFIValue::IntV(r as isize),
            FFIValue::IntV(c as isize),
            FFIValue::BoolV(!screen.hide_cursor()),
        ]
    }

    /// The whole screen as styled runs: a flat vector of
    /// `#(row col text fg bg flags)`. Colours: -1 default, 0-255 indexed,
    /// 256 + 0xRRGGBB truecolour. Flags: 1 bold, 2 italic, 4 underline,
    /// 8 inverse.
    fn runs(&self) -> Vec<FFIValue> {
        let s = self.0.lock().unwrap();
        render::runs(s.parser.screen())
            .into_iter()
            .map(|r| {
                FFIValue::Vector(
                    vec![
                        FFIValue::IntV(r.row as isize),
                        FFIValue::IntV(r.col as isize),
                        FFIValue::StringV(RString::from(r.text)),
                        FFIValue::IntV(r.fg as isize),
                        FFIValue::IntV(r.bg as isize),
                        FFIValue::IntV(r.flags as isize),
                    ]
                    .into(),
                )
            })
            .collect()
    }
}

/// `prog` as a path: as given if it has a `/`, else the first executable
/// file of that name on `path`. portable-pty would look in the current
/// directory first, so a project with a `docker` folder ran that (and the
/// child aborted, as portable-pty closes the pipe std reports exec errors on).
fn resolve_program(prog: &str, path: Option<&std::ffi::OsStr>) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if prog.contains('/') {
        return Some(prog.into());
    }
    std::env::split_paths(path?)
        .map(|dir| dir.join(prog))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

fn wait_code(child: &mut (dyn Child + Send + Sync)) -> i32 {
    match child.wait() {
        Ok(status) => status.exit_code() as i32,
        Err(_) => 1,
    }
}

pub mod render {
    pub struct Run {
        pub row: u16,
        pub col: u16,
        pub text: String,
        pub fg: i64,
        pub bg: i64,
        pub flags: u8,
    }

    fn color(c: vt100::Color) -> i64 {
        match c {
            vt100::Color::Default => -1,
            vt100::Color::Idx(i) => i as i64,
            vt100::Color::Rgb(r, g, b) => 256 + ((r as i64) << 16 | (g as i64) << 8 | b as i64),
        }
    }

    pub fn runs(screen: &vt100::Screen) -> Vec<Run> {
        let (rows, cols) = screen.size();
        let mut out = Vec::new();
        for row in 0..rows {
            let mut cur: Option<Run> = None;
            for col in 0..cols {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let flags = (cell.bold() as u8)
                    | (cell.italic() as u8) << 1
                    | (cell.underline() as u8) << 2
                    | (cell.inverse() as u8) << 3;
                let (fg, bg) = (color(cell.fgcolor()), color(cell.bgcolor()));
                let contents = cell.contents();
                let text: &str = if contents.is_empty() { " " } else { &contents };
                match &mut cur {
                    Some(r) if r.fg == fg && r.bg == bg && r.flags == flags => {
                        r.text.push_str(text)
                    }
                    _ => {
                        if let Some(r) = cur.take() {
                            out.push(r);
                        }
                        cur = Some(Run {
                            row,
                            col,
                            text: text.to_string(),
                            fg,
                            bg,
                            flags,
                        });
                    }
                }
            }
            if let Some(r) = cur {
                out.push(r);
            }
        }
        out
    }
}

/// Answers to terminal queries a TUI sends at start-up (crossterm waits
/// for them): primary device attributes and cursor position.
mod queries {
    /// Private OSC an editor inside the container writes to its terminal to
    /// ask the host editor for something: `ESC ] 5379 ; devcontainer-hx ; NAME BEL`.
    pub const PREFIX: &[u8] = b"\x1b]5379;devcontainer-hx;";

    /// Requests in `carry` + `chunk`. A request split across reads is kept
    /// in `carry` (bounded) and completed by the next chunk.
    pub fn host_requests(carry: &mut Vec<u8>, chunk: &[u8]) -> Vec<String> {
        let mut data = std::mem::take(carry);
        data.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut pos = 0;
        while let Some(i) = data[pos..].windows(PREFIX.len()).position(|w| w == PREFIX) {
            let start = pos + i;
            let body = start + PREFIX.len();
            match data[body..].iter().position(|&b| b == 0x07) {
                Some(end) => {
                    out.push(String::from_utf8_lossy(&data[body..body + end]).into_owned());
                    pos = body + end + 1;
                }
                None => {
                    if data.len() - start <= 256 {
                        *carry = data[start..].to_vec();
                    }
                    return out;
                }
            }
        }
        // A tail that may be the start of the prefix.
        let tail = &data[pos..];
        for n in (1..PREFIX.len().min(tail.len() + 1)).rev() {
            if tail.ends_with(&PREFIX[..n]) {
                *carry = PREFIX[..n].to_vec();
                break;
            }
        }
        out
    }

    #[test]
    fn finds_host_requests() {
        let mut carry = Vec::new();
        let chunk =
            b"abc\x1b]5379;devcontainer-hx;shell\x07\x1b[2Jx\x1b]5379;devcontainer-hx;other\x07";
        assert_eq!(host_requests(&mut carry, chunk), vec!["shell", "other"]);
        assert!(host_requests(&mut carry, b"\x1b]0;title\x07").is_empty());
        assert!(carry.is_empty());
    }

    #[test]
    fn host_request_split_across_reads() {
        let msg = b"xx\x1b]5379;devcontainer-hx;shell\x07yy";
        for cut in 1..msg.len() {
            let mut carry = Vec::new();
            let mut got = host_requests(&mut carry, &msg[..cut]);
            got.extend(host_requests(&mut carry, &msg[cut..]));
            assert_eq!(got, vec!["shell"], "cut at {cut}");
        }
    }

    /// Queries we answer: primary device attributes, cursor position.
    const QUERIES: &[&[u8]] = &[b"\x1b[c", b"\x1b[0c", b"\x1b[6n"];

    /// Feed `chunk` to `parser`, answering each query in it as the screen
    /// is at that point (a cursor move before the query counts).
    pub fn process(parser: &mut vt100::Parser, chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut pos = 0;
        while let Some((at, q)) = QUERIES
            .iter()
            .filter_map(|q| {
                chunk[pos..]
                    .windows(q.len())
                    .position(|w| w == *q)
                    .map(|i| (pos + i, *q))
            })
            .min_by_key(|(i, _)| *i)
        {
            let end = at + q.len();
            parser.process(&chunk[pos..end]);
            if q == b"\x1b[6n" {
                let (r, c) = parser.screen().cursor_position();
                out.extend_from_slice(format!("\x1b[{};{}R", r + 1, c + 1).as_bytes());
            } else {
                out.extend_from_slice(b"\x1b[?62;22c");
            }
            pos = end;
        }
        parser.process(&chunk[pos..]);
        out
    }

    #[test]
    fn answers_queries_where_they_are() {
        let mut p = vt100::Parser::new(24, 80, 0);
        assert_eq!(process(&mut p, b"\x1b[5;10H\x1b[6n"), b"\x1b[5;10R");
        // Output after the query doesn't move the reported position.
        let mut p = vt100::Parser::new(24, 80, 0);
        assert_eq!(process(&mut p, b"abc\x1b[6ndefg"), b"\x1b[1;4R");
        assert_eq!(p.screen().cursor_position(), (0, 7));
        // Each query gets its answer, in order.
        let mut p = vt100::Parser::new(24, 80, 0);
        assert_eq!(
            process(&mut p, b"\x1b[c\x1b[2;2H\x1b[6n\x1b[0c"),
            b"\x1b[?62;22c\x1b[2;2R\x1b[?62;22c"
        );
        assert!(process(&mut p, b"plain text").is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_programs_on_path_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = (
            dir.path().join("a"),
            dir.path().join("b"),
            dir.path().join("c"),
        );
        // a: a directory of that name, b: a file that isn't executable,
        // c: the program.
        std::fs::create_dir_all(a.join("prog")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("prog"), "").unwrap();
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join("prog"), "").unwrap();
        std::fs::set_permissions(c.join("prog"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths([&a, &b, &c]).unwrap();
        assert_eq!(resolve_program("prog", Some(&path)), Some(c.join("prog")));
        assert_eq!(resolve_program("nope", Some(&path)), None);
        assert_eq!(resolve_program("nope", None), None);
        assert_eq!(
            resolve_program("/usr/bin/env", None),
            Some("/usr/bin/env".into())
        );
    }

    /// A program the terminal runs is found on PATH, even when the current
    /// directory has an entry of that name (a project with a `docker/`
    /// folder couldn't open its container editor).
    #[test]
    fn programs_are_not_taken_from_the_current_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sh")).unwrap();
        let t = Term::spawn_in(
            vec!["sh".into(), "-c".into(), "echo started-ok".into()],
            5,
            40,
            Some(dir.path().to_path_buf()),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while t.exit_code().is_none() {
            assert!(std::time::Instant::now() < deadline, "no exit");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let screen = t.0.lock().unwrap().parser.screen().contents();
        assert!(screen.contains("started-ok"), "{screen}");
        assert_eq!(t.exit_code(), Some(0));
    }
}
