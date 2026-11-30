//! Smoke test M0 : `logscope mcp` parle MCP sur de vrais pipes stdio.
//!
//! Vérifie l'initialisation, la liste des outils, l'appel de `ping`, et que stdout ne
//! contient que des messages JSON-RPC (aucun diagnostic ne doit y fuir).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(15);

struct McpChild {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl McpChild {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_logscope"))
            .arg("mcp")
            .env("LOGSCOPE_LOG", "info")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn logscope mcp");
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
        }
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        let mut text = serde_json::to_string(message).expect("serialize");
        text.push('\n');
        stdin.write_all(text.as_bytes()).expect("write");
        stdin.flush().expect("flush");
    }

    /// Lit le prochain message JSON ; échoue si une ligne de stdout n'est pas du JSON.
    fn recv(&self) -> Value {
        let line = self
            .lines
            .recv_timeout(TIMEOUT)
            .expect("MCP response before timeout");
        serde_json::from_str(&line)
            .unwrap_or_else(|err| panic!("non-JSON line on MCP stdout ({err}): {line:?}"))
    }

    /// Lit jusqu'à la réponse portant l'identifiant `id`, en ignorant les notifications.
    fn response(&self, id: u64) -> Value {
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

    fn close(mut self) -> std::process::ExitStatus {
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

#[test]
fn mcp_stdio_initialize_list_and_ping() {
    let mut server = McpChild::spawn();

    server.send(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "logscope-smoke-test", "version": "0"}
        }
    }));
    let init = server.response(1);
    let result = &init["result"];
    assert_eq!(result["serverInfo"]["name"], "logscope", "{init}");
    assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(result["capabilities"]["tools"].is_object(), "{init}");
    assert!(result["protocolVersion"].is_string(), "{init}");

    server.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    server.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}));
    let list = server.response(2);
    let tools = list["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(names, ["ping"], "{list}");

    server.send(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {"name": "ping", "arguments": {}}
    }));
    let call = server.response(3);
    let structured = &call["result"]["structuredContent"];
    assert_eq!(structured["status"], "ok", "{call}");
    assert_eq!(structured["schema_version"], 1);
    assert_ne!(call["result"]["isError"], json!(true), "{call}");

    let status = server.close();
    assert!(status.success(), "logscope mcp exit status: {status}");
}
