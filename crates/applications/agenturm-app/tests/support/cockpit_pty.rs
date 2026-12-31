//! Process-level cockpit driver. The Python helper owns and reaps the PTY child.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

pub struct Cockpit {
    driver: Child,
    commands: Option<ChildStdin>,
    replies: BufReader<ChildStdout>,
}

impl Cockpit {
    #[allow(dead_code)] // Default decision Home mode for new PTY tests.
    pub fn launch(
        binary: &str,
        home: &Path,
        archive: Option<&Path>,
        width: u16,
        height: u16,
    ) -> Self {
        Self::launch_with_classic(binary, home, archive, width, height, false)
    }

    /// Launch the classic Agents control path that legacy cockpit tests assert.
    pub fn launch_classic(
        binary: &str,
        home: &Path,
        archive: Option<&Path>,
        width: u16,
        height: u16,
    ) -> Self {
        Self::launch_with_classic(binary, home, archive, width, height, true)
    }

    fn launch_with_classic(
        binary: &str,
        home: &Path,
        archive: Option<&Path>,
        width: u16,
        height: u16,
        classic: bool,
    ) -> Self {
        let python = std::env::var_os("AGENTURM_TEST_PYTHON")
            .expect("set AGENTURM_TEST_PYTHON to a Python 3 interpreter with pyte installed");
        let mut command = Command::new(python);
        if classic {
            command.env("AGENTURM_CLASSIC_HOME", "1");
        }
        command
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/support/cockpit_pty.py"
            ))
            .arg(binary)
            .arg(home)
            .arg(width.to_string())
            .arg(height.to_string());
        if let Some(archive) = archive {
            command.arg(archive);
        }
        let mut driver = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn cockpit PTY driver");
        let commands = driver.stdin.take();
        let replies = BufReader::new(driver.stdout.take().unwrap());
        let mut cockpit = Self {
            driver,
            commands,
            replies,
        };
        cockpit.reply("launch");
        cockpit
    }

    pub fn key(&mut self, key: &str) {
        self.request(json!({"op": "key", "key": key}));
    }

    /// Send a key and retry if a background refresh swallowed it before the
    /// expected screen appeared. Useful for navigation keys pressed while the
    /// cockpit is briefly pending.
    #[allow(dead_code)]
    pub fn key_until(
        &mut self,
        key: &str,
        present: &[&str],
        absent: &[&str],
        attempts: usize,
    ) -> String {
        for _ in 0..attempts {
            self.key(key);
            let reply = self.request(json!({
                "op": "wait",
                "present": present,
                "absent": absent,
                "timeout": 0.75,
                "soft": true,
            }));
            if reply.get("matched").and_then(|value| value.as_bool()) == Some(true) {
                return reply
                    .get("text")
                    .and_then(|value| value.as_str())
                    .expect("soft PTY wait returns visible screen")
                    .to_owned();
            }
        }
        self.wait(present, absent)
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        self.request(json!({"op": "resize", "width": width, "height": height}));
    }

    pub fn wait(&mut self, present: &[&str], absent: &[&str]) -> String {
        self.request(json!({"op": "wait", "present": present, "absent": absent}))
            .as_str()
            .expect("PTY wait returns the visible screen")
            .to_owned()
    }

    fn request(&mut self, args: Value) -> Value {
        writeln!(self.commands.as_mut().unwrap(), "{args}").expect("send PTY command");
        self.reply(&args.to_string())
    }

    fn reply(&mut self, step: &str) -> Value {
        let mut line = String::new();
        assert_ne!(
            self.replies.read_line(&mut line).unwrap(),
            0,
            "PTY driver exited during {step}"
        );
        let reply: Value = serde_json::from_str(&line).expect("decode PTY driver reply");
        if let Some(error) = reply["error"].as_str() {
            panic!("cockpit PTY {step}: {error}");
        }
        reply["ok"].clone()
    }
}

impl Drop for Cockpit {
    fn drop(&mut self) {
        // EOF tells the driver to terminate and reap the cockpit, even on panic.
        drop(self.commands.take());
        let _ = self.driver.wait();
    }
}
