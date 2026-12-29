use std::path::PathBuf;
use std::process::Command;
use tracing::{error, info};

use crate::window_manager::{EventSink, WindowInfo, WindowManager, WindowManagerEvent};

#[derive(Clone)]
pub struct Niri;

impl Niri {
    pub const fn new() -> Self {
        Self
    }

    fn detect_niri_socket() -> Option<PathBuf> {
        if let Ok(socket_path) = std::env::var("NIRI_SOCKET") {
            let path = PathBuf::from(&socket_path);
            if path.exists() {
                info!("Using NIRI_SOCKET from env: {}", socket_path);
                return Some(path);
            }
            tracing::warn!(
                "NIRI_SOCKET env var set but file doesn't exist: {}",
                socket_path
            );
        }

        let uid = unsafe { libc::getuid() };
        let runtime_dir = format!("/run/user/{uid}");

        if let Ok(entries) = std::fs::read_dir(&runtime_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(filename) = path.file_name() {
                    if filename.to_string_lossy().starts_with("niri.") && path.exists() {
                        info!("Found Niri socket via scan: {}", path.display());
                        return Some(path);
                    }
                }
            }
        }

        None
    }

    fn get_focused_window_info() -> WindowInfo {
        // The socket first: it works when the `niri` binary cannot run (a library it needs
        // was replaced by a system update while niri kept running)
        if let Some(window) = ipc::focused_window() {
            return WindowInfo {
                app_id: window.app_id,
                pid: window.pid,
                title: window.title,
            };
        }
        let Ok(output) = niri_command().args(["msg", "focused-window"]).output() else {
            return WindowInfo {
                app_id: None,
                pid: None,
                title: None,
            };
        };

        if !output.status.success() {
            return WindowInfo {
                app_id: None,
                pid: None,
                title: None,
            };
        }

        let Ok(text) = String::from_utf8(output.stdout) else {
            return WindowInfo {
                app_id: None,
                pid: None,
                title: None,
            };
        };

        let mut app_id = None;
        let mut pid = None;
        let mut title = None;

        for line in text.lines() {
            let trimmed = line.trim();

            if let Some(app_id_part) = trimmed.strip_prefix("App ID:") {
                let id = app_id_part.trim().trim_matches('"');
                app_id = Some(id.to_string());
            } else if let Some(pid_part) = trimmed.strip_prefix("PID:") {
                if let Ok(pid_num) = pid_part.trim().parse::<u32>() {
                    pid = Some(pid_num);
                }
            } else if let Some(title_part) = trimmed.strip_prefix("Title:") {
                let t = title_part.trim().trim_matches('"');
                title = Some(t.to_string());
            }
        }

        WindowInfo { app_id, pid, title }
    }
}

impl Default for Niri {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowManager for Niri {
    fn name(&self) -> &'static str {
        "niri"
    }

    fn is_available(&self) -> bool {
        Self::detect_niri_socket().is_some()
    }

    fn detect_socket(&self) -> Option<PathBuf> {
        Self::detect_niri_socket()
    }

    fn get_focused_window(&self) -> WindowInfo {
        Self::get_focused_window_info()
    }

    fn event_stream_args(&self) -> Vec<&'static str> {
        vec!["msg", "event-stream"]
    }

    fn parse_event(&self, line: &str) -> Option<WindowInfo> {
        if line.starts_with("Window focus changed:") {
            Some(Self::get_focused_window_info())
        } else {
            None
        }
    }
}

/// A `niri` command aimed at the live socket. A shell started before niri restarted keeps a
/// stale `NIRI_SOCKET`, which makes a bare `niri msg` fail; the detected socket wins.
pub fn niri_command() -> Command {
    let mut cmd = Command::new("niri");
    if let Some(socket) = Niri::detect_niri_socket() {
        cmd.env("NIRI_SOCKET", socket);
    }
    cmd
}

/// niri's IPC spoken directly on its socket (one JSON line each way), so keymux does not
/// depend on the `niri` binary being runnable.
pub mod ipc {
    use serde_json::Value;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    /// One window as niri's IPC reports it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct IpcWindow {
        pub id: u32,
        pub title: Option<String>,
        pub app_id: Option<String>,
        pub pid: Option<u32>,
        pub is_focused: bool,
        pub is_floating: bool,
    }

    /// `{"Ok":{"Windows":[...]}}` or `{"Ok":{"FocusedWindow":{...}|null}}` to windows.
    #[must_use]
    pub fn parse_reply(line: &str, kind: &str) -> Option<Vec<IpcWindow>> {
        let reply: Value = serde_json::from_str(line.trim()).ok()?;
        let body = reply.get("Ok")?.get(kind)?;
        let one = |v: &Value| -> Option<IpcWindow> {
            Some(IpcWindow {
                id: u32::try_from(v.get("id")?.as_u64()?).ok()?,
                title: v.get("title").and_then(Value::as_str).map(str::to_owned),
                app_id: v.get("app_id").and_then(Value::as_str).map(str::to_owned),
                pid: v
                    .get("pid")
                    .and_then(Value::as_u64)
                    .and_then(|p| u32::try_from(p).ok()),
                is_focused: v.get("is_focused").and_then(Value::as_bool) == Some(true),
                is_floating: v.get("is_floating").and_then(Value::as_bool) == Some(true),
            })
        };
        match body {
            Value::Array(list) => list.iter().map(one).collect(),
            Value::Null => Some(Vec::new()),
            single => one(single).map(|w| vec![w]),
        }
    }

    fn connect() -> Option<UnixStream> {
        let socket = super::Niri::detect_niri_socket()?;
        let stream = UnixStream::connect(socket).ok()?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        Some(stream)
    }

    fn ask(request: &str, kind: &str) -> Option<Vec<IpcWindow>> {
        let mut stream = connect()?;
        stream
            .write_all(format!("\"{request}\"\n").as_bytes())
            .ok()?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).ok()?;
        parse_reply(&line, kind)
    }

    /// Every window, or `None` when the socket cannot be used.
    #[must_use]
    pub fn windows() -> Option<Vec<IpcWindow>> {
        ask("Windows", "Windows")
    }

    /// The focused window; `None` when there is none or the socket cannot be used.
    #[must_use]
    pub fn focused_window() -> Option<IpcWindow> {
        ask("FocusedWindow", "FocusedWindow")?.into_iter().next()
    }

    /// Whether an event line of the event stream is a focus change.
    #[must_use]
    pub fn is_focus_change(line: &str) -> bool {
        line.starts_with("{\"WindowFocusChanged\"")
    }

    /// Whether an event line of the event stream is a window closing.
    #[must_use]
    pub fn is_window_close(line: &str) -> bool {
        line.starts_with("{\"WindowClosed\"")
    }

    /// The overview's state, if an event line of the event stream reports it. niri sends it
    /// when the stream opens and on every change; one older than the overview never does.
    #[must_use]
    pub fn overview_change(line: &str) -> Option<bool> {
        if !line.starts_with("{\"OverviewOpenedOrClosed\"") {
            return None;
        }
        let event: Value = serde_json::from_str(line).ok()?;
        event
            .get("OverviewOpenedOrClosed")?
            .get("is_open")?
            .as_bool()
    }

    /// Follow the event stream until it ends; `on_event` is called with each line `wanted`
    /// takes and stops the loop by returning false. Whether the stream could be opened.
    pub fn follow(wanted: fn(&str) -> bool, mut on_event: impl FnMut(&str) -> bool) -> bool {
        let Some(mut stream) = connect() else {
            return false;
        };
        let _ = stream.set_read_timeout(None);
        if stream.write_all(b"\"EventStream\"\n").is_err() {
            return false;
        }
        let mut lines = BufReader::new(stream).lines();
        // The first line is the reply: `{"Ok":"Handled"}`
        match lines.next() {
            Some(Ok(reply)) if reply.contains("Handled") => {}
            _ => return false,
        }
        for line in lines {
            let Ok(line) = line else { break };
            if wanted(&line) && !on_event(&line) {
                break;
            }
        }
        true
    }
}

pub fn is_niri_available() -> bool {
    Niri::new().is_available()
}

pub fn start_niri_monitor_sync(tx: impl EventSink) {
    let niri = Niri::new();
    if !niri.is_available() {
        error!("Niri socket not found - is Niri running?");
        return;
    }
    // The event stream is read from the socket itself, not from `niri msg event-stream`, so a
    // `niri` binary that cannot run does not blind keymux. Falls back to the command when the
    // socket cannot be used.
    if let Some(socket) = niri.detect_socket() {
        std::env::set_var("NIRI_SOCKET", socket);
    }
    std::thread::spawn(move || loop {
        info!("niri: following the event stream on its socket");
        let opened = ipc::follow(is_wanted, |line| {
            tx.send_event(ipc::overview_change(line).map_or_else(
                || WindowManagerEvent::WindowFocusChanged(Niri::get_focused_window_info()),
                WindowManagerEvent::OverviewChanged,
            ))
        });
        if !opened {
            error!("niri: event stream socket unusable; trying `niri msg event-stream`");
            niri.start_event_monitor_sync(tx);
            return;
        }
        error!("niri: event stream ended, reconnecting in 5 seconds...");
        // No close would be heard any more; a new stream says if it is still open
        tx.send_event(WindowManagerEvent::OverviewChanged(false));
        std::thread::sleep(std::time::Duration::from_secs(5));
    });
}

/// The event stream lines the monitor passes on.
fn is_wanted(line: &str) -> bool {
    ipc::is_focus_change(line) || ipc::overview_change(line).is_some()
}

/// On a thread of its own: `closed` gets the app_ids still open each time a window closes.
pub fn start_close_monitor(closed: impl Fn(Vec<String>) + Send + 'static) {
    std::thread::spawn(move || loop {
        ipc::follow(ipc::is_window_close, |_| {
            if let Some(windows) = ipc::windows() {
                closed(windows.into_iter().filter_map(|w| w.app_id).collect());
            }
            true
        });
        std::thread::sleep(std::time::Duration::from_secs(5));
    });
}

pub fn get_focused_window() -> WindowInfo {
    Niri::new().get_focused_window()
}

#[cfg(test)]
mod ipc_tests {
    use super::ipc::*;

    #[test]
    fn a_windows_reply_is_read_with_its_extra_fields_ignored() {
        let line = r#"{"Ok":{"Windows":[{"id":49,"title":"a b","app_id":"kitty","pid":7,"workspace_id":1,"is_focused":true,"is_floating":false,"layout":{"tile_size":[1.0,2.0]},"focus_timestamp":{"secs":1,"nanos":2}},{"id":3,"title":null,"app_id":null,"pid":null,"is_focused":false,"is_floating":true}]}}"#;
        let windows = parse_reply(line, "Windows").unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].app_id.as_deref(), Some("kitty"));
        assert_eq!(windows[0].pid, Some(7));
        assert!(windows[0].is_focused);
        assert_eq!(windows[1].title, None);
        assert!(windows[1].is_floating);
    }

    #[test]
    fn a_focused_window_reply_is_one_window_or_none() {
        let one = r#"{"Ok":{"FocusedWindow":{"id":42,"title":"t","app_id":"kitty","pid":9,"is_focused":true,"is_floating":false}}}"#;
        assert_eq!(parse_reply(one, "FocusedWindow").unwrap()[0].id, 42);
        let none = r#"{"Ok":{"FocusedWindow":null}}"#;
        assert_eq!(parse_reply(none, "FocusedWindow").unwrap().len(), 0);
        assert!(parse_reply(r#"{"Err":"no"}"#, "FocusedWindow").is_none());
        assert!(parse_reply("garbage", "Windows").is_none());
    }

    #[test]
    fn the_overview_events_of_the_stream_are_read() {
        let open = r#"{"OverviewOpenedOrClosed":{"is_open":true}}"#;
        let closed = r#"{"OverviewOpenedOrClosed":{"is_open":false}}"#;
        assert_eq!(overview_change(open), Some(true));
        assert_eq!(overview_change(closed), Some(false));
        assert!(super::is_wanted(open) && super::is_wanted(closed));
        assert_eq!(overview_change(r#"{"WindowFocusChanged":{"id":5}}"#), None);
        assert_eq!(overview_change(r#"{"OverviewOpenedOrClosed":{}}"#), None);
        assert!(!super::is_wanted(r#"{"WindowsChanged":{"windows":[]}}"#));
    }

    #[test]
    fn only_focus_changes_of_the_event_stream_count() {
        assert!(is_focus_change(r#"{"WindowFocusChanged":{"id":5}}"#));
        assert!(!is_focus_change(r#"{"WindowsChanged":{"windows":[]}}"#));
        assert!(is_window_close(r#"{"WindowClosed":{"id":5}}"#));
        assert!(!is_window_close(r#"{"WindowsChanged":{"windows":[]}}"#));
    }
}
