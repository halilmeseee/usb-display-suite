//! Machine-readable status for the desktop GUI (`UsbDisplay.exe`, `--gui`).
//!
//! One line per event on stdout: `@ud {json}`. Logs stay on stderr, so the GUI can show them
//! separately. Without `--gui` nothing is printed. Events (field `ev`):
//!
//! | ev        | fields                                                              |
//! |-----------|---------------------------------------------------------------------|
//! | `state`   | `state`: `starting` \| `waiting` (no tablet) \| `tablet` (connecting) |
//! | `session` | `tablet`, `width`, `height`, `fps`, `encoder`, `bitrate_kbps`, `audio` |
//! | `fps`     | `fps`, `mbps` (once per second while streaming)                     |
//! | `audio`   | `device` (loopback endpoint)                                         |
//! | `volume`  | `muted` (Windows volume at 0 / mute: the tablet is silent)          |
//! | `ended`   | `reason`                                                            |
//! | `error`   | `message`                                                           |

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

pub use serde_json::json;

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn enable() {
    ENABLED.store(true, Ordering::Release);
}

pub fn emit(event: serde_json::Value) {
    if !ENABLED.load(Ordering::Acquire) {
        return;
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "@ud {event}");
    let _ = out.flush();
}

/// GUI mode: the GUI owns our stdin. A `stop` line, or the pipe closing because the GUI exited
/// or crashed, ends ud-host at once: the socket closes, the tablet sees the session end, and the
/// GUI can switch the virtual monitor off without leaving a ghost screen behind.
pub fn exit_when_stdin_closes(on_exit: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .name("gui-stdin".into())
        .spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match std::io::stdin().read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line.trim().eq_ignore_ascii_case("stop") => break,
                    Ok(_) => {}
                }
            }
            log::info!("GUI paylaşımı durdurdu; çıkılıyor");
            on_exit();
            std::process::exit(0);
        })
        .expect("gui-stdin thread");
}
