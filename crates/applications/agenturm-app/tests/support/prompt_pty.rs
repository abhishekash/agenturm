//! Minimal self-contained PTY driver and ANSI screen for prompt integration
//! tests. It runs on Linux and macOS without an external Python dependency.

use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
#[link(name = "util")]
unsafe extern "C" {}

// Two cockpit PTYs in one test binary do not share state, but serializing
// them avoids terminal/process-group contention under parallel test runs.
static PTY_SERIAL: Mutex<()> = Mutex::new(());

const PTY_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const PTY_KEY_TIMEOUT: Duration = Duration::from_secs(5);

struct Screen {
    width: usize,
    height: usize,
    cells: Vec<Vec<char>>,
    row: usize,
    col: usize,
}

impl Screen {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width: width.max(1),
            height: height.max(1),
            cells: vec![vec![' '; width.max(1)]; height.max(1)],
            row: 0,
            col: 0,
        }
    }

    fn resize(&mut self, width: usize, height: usize) {
        let width = width.max(1);
        let height = height.max(1);
        let mut cells = vec![vec![' '; width]; height];
        for (row, line) in cells.iter_mut().enumerate() {
            for (col, cell) in line.iter_mut().enumerate() {
                if row < self.height && col < self.width {
                    *cell = self.cells[row][col];
                }
            }
        }
        self.cells = cells;
        self.width = width;
        self.height = height;
        self.row = self.row.min(height - 1);
        self.col = self.col.min(width - 1);
    }

    fn clear(&mut self) {
        for line in &mut self.cells {
            line.fill(' ');
        }
    }

    fn clear_row(&mut self, row: usize, from: usize, to: usize) {
        if row >= self.height {
            return;
        }
        let from = from.min(self.width);
        let to = to.min(self.width);
        for cell in self.cells[row].iter_mut().take(to).skip(from) {
            *cell = ' ';
        }
    }

    fn scroll_up(&mut self) {
        self.cells.remove(0);
        self.cells.push(vec![' '; self.width]);
        self.row = self.height - 1;
    }

    fn put(&mut self, character: char) {
        if self.col >= self.width {
            self.col = 0;
            self.row += 1;
            if self.row >= self.height {
                self.scroll_up();
            }
        }
        self.cells[self.row][self.col] = character;
        self.col += 1;
    }

    fn text(&self) -> String {
        self.cells
            .iter()
            .map(|line| line.iter().collect::<String>().trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

enum ParserMode {
    Ground,
    Escape,
    Csi(Vec<u8>),
    Osc,
    IgnoreString,
    Charset,
}

struct Parser {
    screen: Screen,
    mode: ParserMode,
    pending: Vec<u8>,
}

impl Parser {
    fn new(width: usize, height: usize) -> Self {
        Self {
            screen: Screen::new(width, height),
            mode: ParserMode::Ground,
            pending: Vec::new(),
        }
    }

    fn resize(&mut self, width: usize, height: usize) {
        self.screen.resize(width, height);
    }

    fn feed(&mut self, bytes: &[u8]) {
        let mut index = 0;
        while index < bytes.len() {
            match &mut self.mode {
                ParserMode::Ground => {
                    let byte = bytes[index];
                    if byte == 0x1b {
                        self.mode = ParserMode::Escape;
                        index += 1;
                    } else if byte < 0x20 {
                        match byte {
                            b'\r' => self.screen.col = 0,
                            b'\n' => {
                                self.screen.row += 1;
                                if self.screen.row >= self.screen.height {
                                    self.screen.scroll_up();
                                }
                            }
                            0x08 => self.screen.col = self.screen.col.saturating_sub(1),
                            b'\t' => {
                                self.screen.col =
                                    ((self.screen.col / 8) + 1).min(self.screen.width - 1) * 8;
                                self.screen.col = self.screen.col.min(self.screen.width - 1);
                            }
                            _ => {}
                        }
                        index += 1;
                    } else if byte < 0x80 {
                        self.screen.put(byte as char);
                        index += 1;
                    } else {
                        let remaining = &bytes[index..];
                        let needed = if byte & 0xe0 == 0xc0 {
                            2
                        } else if byte & 0xf0 == 0xe0 {
                            3
                        } else if byte & 0xf8 == 0xf0 {
                            4
                        } else {
                            1
                        };
                        if remaining.len() < needed {
                            self.pending.extend_from_slice(remaining);
                            break;
                        }
                        match std::str::from_utf8(&remaining[..needed]) {
                            Ok(text) => {
                                for character in text.chars() {
                                    self.screen.put(character);
                                }
                                index += needed;
                            }
                            Err(_) => {
                                self.screen.put('\u{fffd}');
                                index += 1;
                            }
                        }
                    }
                }
                ParserMode::Escape => {
                    let byte = bytes[index];
                    index += 1;
                    match byte {
                        b'[' => self.mode = ParserMode::Csi(Vec::new()),
                        b']' => self.mode = ParserMode::Osc,
                        b'(' | b')' | b'*' | b'+' => self.mode = ParserMode::Charset,
                        b'P' | b'^' | b'_' => self.mode = ParserMode::IgnoreString,
                        _ => self.mode = ParserMode::Ground,
                    }
                }
                ParserMode::Charset => {
                    index += 1;
                    self.mode = ParserMode::Ground;
                }
                ParserMode::Osc => {
                    let byte = bytes[index];
                    index += 1;
                    if byte == 0x07 {
                        self.mode = ParserMode::Ground;
                    } else if byte == 0x1b {
                        self.mode = ParserMode::Escape;
                    }
                }
                ParserMode::IgnoreString => {
                    let byte = bytes[index];
                    index += 1;
                    if byte == 0x07 {
                        self.mode = ParserMode::Ground;
                    } else if byte == 0x1b {
                        self.mode = ParserMode::Escape;
                    }
                }
                ParserMode::Csi(parameters) => {
                    let byte = bytes[index];
                    index += 1;
                    if (0x40..=0x7e).contains(&byte) {
                        let params = std::mem::take(parameters);
                        self.mode = ParserMode::Ground;
                        self.apply_csi(&params, byte);
                    } else if parameters.len() < 64 {
                        parameters.push(byte);
                    }
                }
            }
        }
    }

    fn apply_csi(&mut self, params: &[u8], final_byte: u8) {
        let text = String::from_utf8_lossy(params);
        let private = text.starts_with('?') || text.starts_with('>') || text.starts_with('!');
        let numbers: Vec<usize> = text
            .trim_start_matches(['?', '>', '!'])
            .split([';', ':'])
            .map(|part| part.parse::<usize>().unwrap_or(0))
            .collect();
        let count = numbers
            .first()
            .copied()
            .filter(|value| *value > 0)
            .unwrap_or(1);
        match final_byte {
            b'H' | b'f' => {
                let row = numbers.first().copied().filter(|v| *v > 0).unwrap_or(1) - 1;
                let col = numbers.get(1).copied().filter(|v| *v > 0).unwrap_or(1) - 1;
                self.screen.row = row.min(self.screen.height - 1);
                self.screen.col = col.min(self.screen.width - 1);
            }
            b'A' => self.screen.row = self.screen.row.saturating_sub(count),
            b'B' => self.screen.row = (self.screen.row + count).min(self.screen.height - 1),
            b'C' => self.screen.col = (self.screen.col + count).min(self.screen.width - 1),
            b'D' => self.screen.col = self.screen.col.saturating_sub(count),
            b'E' => {
                self.screen.row = (self.screen.row + count).min(self.screen.height - 1);
                self.screen.col = 0;
            }
            b'F' => {
                self.screen.row = self.screen.row.saturating_sub(count);
                self.screen.col = 0;
            }
            b'G' => {
                self.screen.col = numbers
                    .first()
                    .copied()
                    .filter(|v| *v > 0)
                    .unwrap_or(1)
                    .saturating_sub(1)
                    .min(self.screen.width - 1);
            }
            b'd' => {
                self.screen.row = numbers
                    .first()
                    .copied()
                    .filter(|v| *v > 0)
                    .unwrap_or(1)
                    .saturating_sub(1)
                    .min(self.screen.height - 1);
            }
            b'J' => match numbers.first().copied().unwrap_or(0) {
                0 => {
                    self.screen
                        .clear_row(self.screen.row, self.screen.col, self.screen.width);
                    for row in (self.screen.row + 1)..self.screen.height {
                        self.screen.clear_row(row, 0, self.screen.width);
                    }
                }
                1 => {
                    for row in 0..self.screen.row {
                        self.screen.clear_row(row, 0, self.screen.width);
                    }
                    self.screen
                        .clear_row(self.screen.row, 0, self.screen.col + 1);
                }
                _ => self.screen.clear(),
            },
            b'K' => match numbers.first().copied().unwrap_or(0) {
                0 => self
                    .screen
                    .clear_row(self.screen.row, self.screen.col, self.screen.width),
                1 => self
                    .screen
                    .clear_row(self.screen.row, 0, self.screen.col + 1),
                _ => self.screen.clear_row(self.screen.row, 0, self.screen.width),
            },
            b'X' => self.screen.clear_row(
                self.screen.row,
                self.screen.col,
                self.screen.col.saturating_add(count),
            ),
            b'P' => {
                let row = self.screen.row;
                let start = self.screen.col.min(self.screen.width);
                let end = start.saturating_add(count).min(self.screen.width);
                for col in start..end {
                    let source = col + (end - start);
                    self.screen.cells[row][col] = if source < self.screen.width {
                        self.screen.cells[row][source]
                    } else {
                        ' '
                    };
                }
                for col in end..self.screen.width {
                    let source = col + (end - start);
                    self.screen.cells[row][col] = if source < self.screen.width {
                        self.screen.cells[row][source]
                    } else {
                        ' '
                    };
                }
            }
            b'@' => {
                let row = self.screen.row;
                let start = self.screen.col.min(self.screen.width);
                let end = start.saturating_add(count).min(self.screen.width);
                for col in (start..end).rev() {
                    let dest = col + (end - start);
                    if dest < self.screen.width {
                        self.screen.cells[row][dest] = self.screen.cells[row][col];
                    }
                }
                self.screen.clear_row(row, start, end);
            }
            b'h' | b'l' if private && text.contains("1049") && final_byte == b'h' => {
                self.screen.clear();
                self.screen.row = 0;
                self.screen.col = 0;
            }
            _ => {}
        }
    }
}

/// The terminal line-discipline settings this test compares across a TUI
/// session. Input, output, local flags and control characters are enough to
/// distinguish raw mode from the restored terminal without relying on private
/// platform padding or speed encodings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermiosState {
    iflag: libc::tcflag_t,
    oflag: libc::tcflag_t,
    cflag: libc::tcflag_t,
    lflag: libc::tcflag_t,
    cc: Vec<libc::cc_t>,
}

impl TermiosState {
    fn read(fd: RawFd) -> Self {
        let mut termios: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: `termios` is a valid writable struct for the live PTY fd.
        assert_eq!(
            unsafe { libc::tcgetattr(fd, &mut termios) },
            0,
            "read PTY terminal settings: {}",
            io::Error::last_os_error()
        );
        Self {
            iflag: termios.c_iflag,
            oflag: termios.c_oflag,
            cflag: termios.c_cflag,
            lflag: termios.c_lflag,
            cc: termios.c_cc.to_vec(),
        }
    }

    pub fn is_raw(&self) -> bool {
        self.lflag & (libc::ICANON | libc::ECHO | libc::ISIG) == 0
    }
}

pub struct Pty {
    master: fs::File,
    child: Child,
    pid: libc::pid_t,
    parser: Parser,
    transcript: Vec<u8>,
    timeout: Duration,
    eof: bool,
    baseline_termios: TermiosState,
    reaped: bool,
    _serial: MutexGuard<'static, ()>,
}

impl Pty {
    pub fn launch(
        binary: &str,
        home: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        width: u16,
        height: u16,
    ) -> Self {
        // Darwin and Linux declare openpty's termp/winp as mutable vs const
        // pointers respectively; mutable locals coerce to both signatures.
        let mut size = libc::winsize {
            ws_row: height,
            ws_col: width,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let termp: *mut libc::termios = std::ptr::null_mut();
        let winp: *mut libc::winsize = &mut size;
        let (mut parent, mut child_fd) = (-1, -1);
        // SAFETY: valid output pointers for the descriptors and termp/winp.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut parent,
                    &mut child_fd,
                    std::ptr::null_mut(),
                    termp,
                    winp,
                )
            },
            0
        );
        // SAFETY: openpty transferred ownership of both descriptors.
        let (parent, child_file) = unsafe {
            (
                fs::File::from_raw_fd(parent),
                fs::File::from_raw_fd(child_fd),
            )
        };
        // SAFETY: live descriptors owned by this test.
        for fd in [parent.as_raw_fd(), child_file.as_raw_fd()] {
            assert_eq!(
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
                0
            );
        }
        let flags = unsafe { libc::fcntl(parent.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0, "read PTY master flags");
        assert_eq!(
            unsafe { libc::fcntl(parent.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0,
            "make PTY master nonblocking"
        );
        let serial = PTY_SERIAL
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let baseline_termios = TermiosState::read(parent.as_raw_fd());
        let mut command = Command::new(binary);
        command
            .args(args)
            .env_clear()
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("LANG", "C.UTF-8")
            .env("TERM", "xterm-256color")
            .env("TMPDIR", home);
        for (key, value) in env {
            command.env(key, value);
        }
        command
            .stdin(child_file.try_clone().unwrap())
            .stdout(child_file.try_clone().unwrap())
            .stderr(child_file);
        // SAFETY: the post-fork callback calls only async-signal-safe libc APIs.
        unsafe {
            command.pre_exec(|| {
                let request = libc::TIOCSCTTY as libc::c_ulong;
                if libc::setsid() == -1 || libc::ioctl(libc::STDIN_FILENO, request, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("spawn cockpit PTY child");
        let pid = libc::pid_t::try_from(child.id()).expect("cockpit PID fits pid_t");
        Self {
            master: parent,
            child,
            pid,
            parser: Parser::new(usize::from(width), usize::from(height)),
            transcript: Vec::new(),
            timeout: PTY_WAIT_TIMEOUT,
            eof: false,
            baseline_termios,
            reaped: false,
            _serial: serial,
        }
    }

    pub fn key(&mut self, keys: &str) {
        let bytes = keys.as_bytes();
        let deadline = Instant::now() + PTY_KEY_TIMEOUT;
        let mut written = 0;
        while written < bytes.len() {
            match (&self.master).write(&bytes[written..]) {
                Ok(0) => panic!("cockpit PTY accepted no input bytes for {keys:?}"),
                Ok(count) => written += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let now = Instant::now();
                    if now >= deadline {
                        panic!(
                            "timed out after {:?} writing cockpit PTY input {keys:?} ({written}/{} bytes)\n--- screen ---\n{}",
                            PTY_KEY_TIMEOUT,
                            bytes.len(),
                            self.screen()
                        );
                    }
                    let mut poll = libc::pollfd {
                        fd: self.master.as_raw_fd(),
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    let remaining = (deadline - now).min(Duration::from_millis(50));
                    let timeout = i32::try_from(remaining.as_millis()).unwrap_or(50);
                    // SAFETY: one initialized pollfd is passed for the live PTY.
                    let ready = unsafe { libc::poll(&mut poll, 1, timeout) };
                    if ready < 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::Interrupted {
                            panic!("poll cockpit PTY input {keys:?}: {error}");
                        }
                    } else if ready > 0
                        && (poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
                    {
                        panic!(
                            "cockpit PTY rejected input {keys:?} (revents {})\n--- screen ---\n{}",
                            poll.revents,
                            self.screen()
                        );
                    }
                }
                Err(error) => panic!("write cockpit PTY input {keys:?}: {error}"),
            }
        }
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        let size = libc::winsize {
            ws_row: height,
            ws_col: width,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: TIOCSWINSZ reads one initialized winsize for the live PTY.
        let request = libc::TIOCSWINSZ as libc::c_ulong;
        assert_eq!(
            unsafe { libc::ioctl(self.master.as_raw_fd(), request, &size) },
            0
        );
        self.parser.resize(usize::from(width), usize::from(height));
    }

    pub fn screen(&self) -> String {
        self.parser.screen.text()
    }

    pub fn transcript(&self) -> &[u8] {
        &self.transcript
    }

    pub fn transcript_contains(&self, needle: &str) -> bool {
        self.transcript
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
    }

    /// Current line-discipline settings on this PTY. The master descriptor
    /// reads the same terminal settings as the child's controlling slave.
    pub fn termios(&self) -> TermiosState {
        TermiosState::read(self.master.as_raw_fd())
    }

    pub fn termios_is_raw(&self) -> bool {
        self.termios().is_raw()
    }

    pub fn termios_matches_baseline(&self) -> bool {
        self.termios() == self.baseline_termios
    }

    /// Send a signal to the child's session/process group. Used only for the
    /// explicit interrupt-during-launch recovery test.
    pub fn signal(&self, signal: libc::c_int) -> bool {
        // SAFETY: negative pid targets the dedicated session group created in
        // `pre_exec`; no other process shares it.
        unsafe { libc::kill(-self.pid, signal) == 0 }
    }

    /// Wait for the child to exit while draining pending PTY output. Returns
    /// `None` on timeout. Unlike `Drop`, this preserves the exit status and
    /// transcript teardown bytes for assertions.
    pub fn wait_exit(&mut self, timeout: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            self.read_available();
            if let Ok(Some(status)) = self.child.try_wait() {
                self.reaped = true;
                // Drain the final restore-cursor/leave-alternate-screen bytes.
                self.drain_after_exit();
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn drain_after_exit(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(200);
        while Instant::now() < deadline && !self.eof {
            let mut poll = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one initialized pollfd is passed for the live PTY.
            let ready = unsafe { libc::poll(&mut poll, 1, 10) };
            if ready <= 0 || !self.read_ready() {
                break;
            }
        }
    }

    /// Whether any process remains in the child's dedicated process group.
    /// After the cockpit exits cleanly this must be false (no stray children).
    pub fn process_group_exists(&self) -> bool {
        // SAFETY: signal zero only probes the dedicated process group.
        if unsafe { libc::kill(-self.pid, 0) } == 0 {
            return true;
        }
        io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    pub fn wait(&mut self, present: &[&str], absent: &[&str]) -> String {
        self.wait_for(present, absent, self.timeout)
    }

    pub fn wait_for(&mut self, present: &[&str], absent: &[&str], timeout: Duration) -> String {
        let started = Instant::now();
        let deadline = started + timeout;
        loop {
            self.read_available();
            let screen = self.screen();
            if present.iter().all(|token| screen.contains(token))
                && absent.iter().all(|token| !screen.contains(token))
            {
                return screen;
            }
            let status = self.child.try_wait();
            if self.eof {
                panic!(
                    "cockpit PTY closed before {present:?} without {absent:?} after {:?}\n--- screen ---\n{screen}\n--- child status: {status:?} ---",
                    started.elapsed()
                );
            }
            let now = Instant::now();
            if now >= deadline {
                panic!(
                    "timed out waiting for {present:?} without {absent:?} after {:?}\n--- screen ---\n{screen}\n--- child status: {status:?} ---",
                    started.elapsed()
                );
            }
            let mut poll = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one initialized pollfd is passed for the live PTY.
            let ready = unsafe {
                libc::poll(
                    &mut poll,
                    1,
                    i32::try_from((deadline - now).min(Duration::from_millis(50)).as_millis())
                        .unwrap_or(50),
                )
            };
            if ready > 0 {
                self.read_ready();
            } else if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    panic!(
                        "poll cockpit PTY while waiting for {present:?}: {error}\n--- screen ---\n{screen}"
                    );
                }
            }
        }
    }

    pub fn settle(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            self.read_available();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn read_available(&mut self) {
        // Bound each drain so a continuously redrawing child cannot keep the
        // caller inside this helper past wait_for's deadline.
        let deadline = Instant::now() + Duration::from_millis(20);
        for _ in 0..64 {
            if Instant::now() >= deadline {
                return;
            }
            let mut poll = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one initialized pollfd is passed for the live PTY.
            if unsafe { libc::poll(&mut poll, 1, 0) } <= 0 {
                return;
            }
            if !self.read_ready() {
                return;
            }
        }
    }

    fn read_ready(&mut self) -> bool {
        let mut buffer = [0u8; 8192];
        let mut file = &self.master;
        match file.read(&mut buffer) {
            Ok(0) => {
                self.eof = true;
                false
            }
            Ok(read) => {
                self.transcript.extend_from_slice(&buffer[..read]);
                self.parser.feed(&buffer[..read]);
                true
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => false,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => false,
            Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                self.eof = true;
                false
            }
            Err(error) => panic!("read cockpit PTY: {error}"),
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if !self.reaped {
            match self.child.try_wait() {
                Ok(Some(_)) => {
                    self.reaped = true;
                }
                Ok(None) => {
                    // The child is a session/process-group leader from launch's
                    // pre_exec setsid; kill the group so descendants cannot
                    // outlive the PTY, then reap with a bound instead of
                    // waiting forever.
                    // SAFETY: negative pid targets only this test child's group.
                    unsafe {
                        libc::kill(-self.pid, libc::SIGKILL);
                    }
                    let _ = self.child.kill();
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while Instant::now() < deadline {
                        match self.child.try_wait() {
                            Ok(Some(_)) | Err(_) => {
                                self.reaped = true;
                                break;
                            }
                            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                        }
                    }
                }
                Err(_) => {}
            }
        }
        if self.process_group_exists() {
            // SAFETY: negative pid targets only this test child's process group.
            unsafe {
                libc::kill(-self.pid, libc::SIGKILL);
            }
        }
    }
}
