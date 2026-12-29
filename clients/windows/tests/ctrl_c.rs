//! Ctrl+C (here Ctrl+Break, which can be sent to one process group) stops
//! `skynet-windows` cleanly: the brain hears of the stop and the exit status
//! says that the person stopped the run. The real binary with fake backends
//! and a stand-in for the brain; compiled on Windows only.

#![cfg(windows)]

use std::net::TcpListener;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::Message;
use windows::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

const AS_HELPER: &str = "SKYNET_CTRL_C_HELPER";

#[test]
fn ctrl_c_tells_the_brain_and_ends_the_run_as_stopped() {
    // A control event reaches only programs that share the sender's console:
    // this test runs once more in a hidden console of its own.
    if std::env::var_os(AS_HELPER).is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ctrl_c_tells_the_brain_and_ends_the_run_as_stopped", "--nocapture"])
            .env(AS_HELPER, "1")
            .creation_flags(CREATE_NO_WINDOW.0)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let (tx, heard) = channel();
    std::thread::spawn(move || {
        let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        let event = |kind: &str, data: Value| {
            Message::text(json!({"type": kind, "id": "e", "session": "s_1", "ts": 1.0, "data": data}).to_string())
        };
        ws.send(event("session.created", json!({"session": "s_1", "brain": "test"}))).unwrap();
        while let Ok(message) = ws.read() {
            let Message::Text(text) = message else { continue };
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["type"] == "input.text.append" {
                ws.send(event("task.updated", json!({"task_id": 1, "state": "active", "title": "test"}))).unwrap();
                let _ = tx.send("request".to_string());
            } else if v["type"] == "computer.input.nack" {
                let _ = tx.send(v["data"]["scope"].to_string());
            }
        }
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-windows"))
        .args(["--fake", "--brain", &url, "--text", "wait for me"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .creation_flags(CREATE_NEW_PROCESS_GROUP.0)
        .spawn()
        .unwrap();
    assert_eq!(heard.recv_timeout(Duration::from_secs(20)).unwrap(), "request");
    // SAFETY: the event goes to the group of the child, which leads it.
    unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, child.id()) }.unwrap();
    let began = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if began.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            panic!("the run goes on");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(3));
    assert_eq!(heard.recv_timeout(Duration::from_secs(5)).unwrap(), "\"escape\"");
}
