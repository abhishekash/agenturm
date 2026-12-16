//! Minimal self-contained PTY driver and ANSI screen for prompt integration
//! tests. It runs on Linux and macOS without an external Python dependency.

use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
#[link(name = "util")]
unsafe extern "C" {}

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

pub struct Pty {
    master: fs::File,
    child: Child,
    parser: Parser,
    transcript: Vec<u8>,
    timeout: Duration,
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
        let child = command.spawn().unwrap();
        Self {
            master: parent,
            child,
            parser: Parser::new(usize::from(width), usize::from(height)),
            transcript: Vec::new(),
            timeout: Duration::from_secs(15),
        }
    }

    pub fn key(&mut self, keys: &str) {
        self.master
            .write_all(keys.as_bytes())
            .expect("write cockpit PTY input");
        self.master.flush().ok();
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

    pub fn wait(&mut self, present: &[&str], absent: &[&str]) -> String {
        self.wait_for(present, absent, self.timeout)
    }

    pub fn wait_for(&mut self, present: &[&str], absent: &[&str], timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            self.read_available();
            let screen = self.screen();
            if present.iter().all(|token| screen.contains(token))
                && absent.iter().all(|token| !screen.contains(token))
            {
                return screen;
            }
            let now = Instant::now();
            if now >= deadline {
                panic!(
                    "timed out waiting for {present:?} without {absent:?}\n--- screen ---\n{screen}\n--- child status: {:?} ---",
                    self.child.try_wait()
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
        loop {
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
            Ok(0) => false,
            Ok(read) => {
                self.transcript.extend_from_slice(&buffer[..read]);
                self.parser.feed(&buffer[..read]);
                true
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => true,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => false,
            Err(error) if error.raw_os_error() == Some(libc::EIO) => false,
            Err(error) => panic!("read cockpit PTY: {error}"),
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
