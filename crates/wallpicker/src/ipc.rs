use crate::gl_renderer::WakePipe;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use wallpal_core::config::runtime_socket_path;

/// Try signaling an already-running `wallpicker` instance to toggle/close.
/// Returns `true` if an existing instance received the command.
pub fn try_toggle_existing() -> bool {
    let sock = runtime_socket_path();
    if !sock.exists() {
        return false;
    }
    match UnixStream::connect(&sock) {
        Ok(mut stream) => {
            let _ = stream.write_all(b"toggle\n");
            true
        }
        Err(_) => {
            // Stale socket left from crash
            let _ = fs::remove_file(&sock);
            false
        }
    }
}

/// Start listening on the IPC socket for `"toggle"` / `"close"` commands.
/// Wakes the GTK main loop immediately via `wake_pipe` on every message.
pub fn start_ipc_listener(wake_pipe: Arc<WakePipe>) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    let sock = runtime_socket_path();
    let _ = fs::remove_file(&sock);

    thread::spawn(move || {
        let Ok(listener) = UnixListener::bind(&sock) else {
            return;
        };
        for conn in listener.incoming() {
            let Ok(mut stream) = conn else {
                continue;
            };
            let mut buf = String::new();
            if stream.read_to_string(&mut buf).is_ok() {
                let cmd = buf.trim().to_string();
                if !cmd.is_empty() && tx.send(cmd).is_ok() {
                    wake_pipe.notify();
                }
            }
        }
    });

    rx
}

pub fn cleanup_ipc_socket() {
    let _ = fs::remove_file(runtime_socket_path());
}
