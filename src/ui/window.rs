use std::collections::HashMap;

use crate::gamemode_state::{GlobalOverride, WindowOverride};
pub use crate::niri::gamemode_detection::GameModeState;

#[derive(Debug, Clone)]
pub struct Window {
    pub id: u32,
    pub title: String,
    pub app_id: String,
    pub pid: u32,
    pub is_floating: bool,
    pub is_focused: bool,
}

impl Window {
    /// The game mode this window should be in: the programmed heuristics, then the daemon's
    /// current global/per-app_id overrides (`keymux gamemode`), so callers like
    /// `keymux debug` show what's actually active, not just the raw
    /// heuristic guess.
    pub fn effective_game_mode_state(
        &self,
        global_override: GlobalOverride,
        window_overrides: &HashMap<String, WindowOverride>,
    ) -> GameModeState {
        crate::niri::gamemode_detection::resolve_effective_game_mode(
            Some(&self.app_id),
            Some(self.pid),
            Some(&self.title),
            global_override,
            window_overrides,
        )
    }
}

/// Get all windows from niri
///
/// Asked on niri's socket first (it needs no `niri` binary, which cannot run after a system
/// update replaced a library it links); `niri msg windows` is the fallback.
pub fn get_all_windows() -> Result<Vec<Window>, String> {
    if let Some(list) = crate::niri::niri::ipc::windows() {
        return Ok(list
            .into_iter()
            .map(|w| Window {
                id: w.id,
                title: w.title.unwrap_or_default(),
                app_id: w.app_id.unwrap_or_default(),
                pid: w.pid.unwrap_or(0),
                is_floating: w.is_floating,
                is_focused: w.is_focused,
            })
            .collect());
    }
    let output = crate::niri::niri::niri_command()
        .args(["msg", "windows"])
        .output()
        .map_err(|e| format!("Failed to run niri: {}", e))?;

    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        let why = why.lines().next().unwrap_or("").trim();
        return Err(if why.is_empty() {
            "niri command failed".to_string()
        } else {
            format!("niri command failed: {why}")
        });
    }

    let text = String::from_utf8_lossy(&output.stdout);
    Ok(parse_niri_windows(&text))
}

/// Parse niri windows output
fn parse_niri_windows(text: &str) -> Vec<Window> {
    let mut windows = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i].trim();

        // Look for window header: "Window ID <id>: (focused)"
        if let Some(window_start) = line.strip_prefix("Window ID ") {
            let parts: Vec<&str> = window_start.split(':').collect();
            if !parts.is_empty() {
                let id_part = parts[0].trim();
                if let Ok(id) = id_part.parse::<u32>() {
                    let is_focused = line.contains("(focused)");

                    // Parse window properties
                    let mut window = Window {
                        id,
                        title: String::new(),
                        app_id: String::new(),
                        pid: 0,
                        is_floating: false,
                        is_focused,
                    };

                    // Look ahead for properties
                    let mut j = i + 1;
                    while j < lines.len() && lines[j].starts_with("  ") {
                        let prop_line = lines[j].trim();

                        if let Some(title) = prop_line.strip_prefix("Title: ") {
                            window.title = title.trim_matches('"').to_string();
                        } else if let Some(app_id) = prop_line.strip_prefix("App ID: ") {
                            window.app_id = app_id.trim_matches('"').to_string();
                        } else if let Some(pid_str) = prop_line.strip_prefix("PID: ") {
                            window.pid = pid_str.parse().unwrap_or(0);
                        } else if prop_line == "Is floating: yes" {
                            window.is_floating = true;
                        }

                        j += 1;
                    }

                    windows.push(window);
                    i = j - 1; // Adjust for outer loop increment
                }
            }
        }

        i += 1;
    }

    windows
}

/// Get terminal width for responsive formatting
pub fn get_terminal_width() -> usize {
    match crossterm::terminal::size() {
        Ok((width, _)) => width as usize,
        Err(_) => 80, // Default width
    }
}
