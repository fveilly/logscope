//! Minimal MCP client over the real stdio pipes of `logscope mcp`.

#![allow(dead_code)]

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use serde_json::{Value, json};

pub const TIMEOUT: Duration = Duration::from_secs(30);

pub struct McpChild {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl McpChild {
    /// Starts `logscope mcp`, optionally with a project directory and a state directory.
    pub fn spawn(project: Option<&Path>, home: Option<&Path>) -> Self {
        Self::spawn_with(project, home, None)
    }

    /// Same, with a configuration file.
    pub fn spawn_with(project: Option<&Path>, home: Option<&Path>, config: Option<&Path>) -> Self {
        Self::spawn_env(project, home, config, &[])
    }

    /// Same, with more environment variables.
    pub fn spawn_env(
        project: Option<&Path>,
        home: Option<&Path>,
        config: Option<&Path>,
        vars: &[(&str, &OsStr)],
    ) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_logscope"));
        command
            .arg("mcp")
            .env("LOGSCOPE_LOG", "info")
            .env_remove("LOGSCOPE_ALLOWED_ROOTS")
            // Built-in profiles and default configuration, whatever the machine's own.
            .env(
                "LOGSCOPE_PROFILES_DIR",
                std::env::temp_dir().join("logscope-test-no-user-profiles"),
            )
            .env(
                "LOGSCOPE_CONFIG",
                std::env::temp_dir().join("logscope-test-no-config.toml"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(p) = project {
            command.env("CLAUDE_PROJECT_DIR", p);
        }
        if let Some(h) = home {
            command.env("LOGSCOPE_HOME", h);
        }
        if let Some(c) = config {
            command.env("LOGSCOPE_CONFIG", c);
        }
        for (k, v) in vars {
            command.env(k, v);
        }
        let mut child = command.spawn().expect("spawn logscope mcp");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines: rx,
            next_id: 100,
        }
    }

    pub fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        let mut text = serde_json::to_string(message).expect("serialize");
        text.push('\n');
        stdin.write_all(text.as_bytes()).expect("write");
        stdin.flush().expect("flush");
    }

    /// Reads the next JSON message; fails if a stdout line is not JSON.
    pub fn recv(&self) -> Value {
        let line = self
            .lines
            .recv_timeout(TIMEOUT)
            .expect("MCP response before timeout");
        serde_json::from_str(&line)
            .unwrap_or_else(|err| panic!("non-JSON line on MCP stdout ({err}): {line:?}"))
    }

    /// Reads until the response with id `id`, skipping notifications.
    pub fn response(&self, id: u64) -> Value {
        loop {
            let message = self.recv();
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
            assert!(
                message.get("method").is_some(),
                "unexpected non-notification message: {message}"
            );
        }
    }

    /// initialize + initialized.
    pub fn initialize(&mut self) -> Value {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "logscope-test", "version": "0"}
            }
        }));
        let init = self.response(1);
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        init
    }

    /// Calls a tool; returns (is_error, text of the first content block, whole response).
    pub fn call(&mut self, name: &str, arguments: Value) -> (bool, String, Value) {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }));
        let response = self.response(id);
        let result = &response["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no text content: {response}"))
            .to_owned();
        (result["isError"] == json!(true), text, response)
    }

    /// Calls a tool that must succeed and returns its parsed envelope.
    pub fn ok(&mut self, name: &str, arguments: Value) -> (Value, usize) {
        let (is_error, text, _) = self.call(name, arguments);
        assert!(!is_error, "{name} failed: {text}");
        (
            serde_json::from_str(&text).expect("JSON envelope"),
            text.len(),
        )
    }

    /// Calls a tool that must fail and returns its error code.
    pub fn err(&mut self, name: &str, arguments: Value) -> String {
        let (is_error, text, _) = self.call(name, arguments);
        assert!(is_error, "{name} should fail: {text}");
        let body: Value = serde_json::from_str(&text).expect("JSON error body");
        body["error"]["code"].as_str().expect("code").to_owned()
    }

    pub fn close(mut self) -> std::process::ExitStatus {
        drop(self.stdin.take());
        let deadline = std::time::Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            if std::time::Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("logscope mcp did not exit after stdin was closed");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
