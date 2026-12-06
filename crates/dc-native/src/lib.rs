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
        .register_fn("dc-job-shell-argv", engine_ffi::Job::shell_argv);
    module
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
}

#[derive(Clone)]
pub struct Term(Arc<Mutex<State>>);

impl Custom for Term {}

impl Term {
    /// `(term-spawn (list "prog" "arg" ...) rows cols)`
    fn spawn(argv: Vec<String>, rows: usize, cols: usize) -> Result<Term, String> {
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
        let mut cmd = CommandBuilder::new(prog);
        cmd.args(args);
        if let Ok(cwd) = std::env::current_dir() {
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
        }));

        let st = state.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 65536];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut s = st.lock().unwrap();
                        let replies = queries::replies(&buf[..n], &s.parser);
                        s.parser.process(&buf[..n]);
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
    pub fn replies(chunk: &[u8], parser: &vt100::Parser) -> Vec<u8> {
        let mut out = Vec::new();
        let find = |pat: &[u8]| chunk.windows(pat.len()).any(|w| w == pat);
        if find(b"\x1b[c") || find(b"\x1b[0c") {
            out.extend_from_slice(b"\x1b[?62;22c");
        }
        if find(b"\x1b[6n") {
            let (r, c) = parser.screen().cursor_position();
            out.extend_from_slice(format!("\x1b[{};{}R", r + 1, c + 1).as_bytes());
        }
        out
    }
}
