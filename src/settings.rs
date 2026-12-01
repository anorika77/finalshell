use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{fs, io, path::{Path, PathBuf}};

pub const DEFAULT_KEEPALIVE_SECONDS: i64 = 30;
pub const MAX_KEEPALIVE_SECONDS: i64 = 3600;
pub const KEEPALIVE_OFF: i64 = -1;
pub const DEFAULT_TERM_FONT_FAMILY: &str = "JetBrains Mono, Cascadia Mono, Consolas, Menlo, DejaVu Sans Mono, monospace";
pub const DEFAULT_TERM_FONT_SIZE: f32 = 13.5;
pub const DEFAULT_TERM_THEME: &str = "Tomorrow Night";
pub const DEFAULT_BACKGROUND_OPACITY: f32 = 30.0;
pub const LEFT_PANEL_CONNECTIONS: &str = "connections";
pub const PANEL_RIGHT: &str = "right";
pub const GEO_ON: &str = "on";
pub const GEO_OFF: &str = "off";
pub const BACKGROUND_CONTAIN: &str = "contain";
pub const BACKGROUND_TILE: &str = "tile";

fn is_default<T: Default + PartialEq>(value: &T) -> bool { value == &T::default() }

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Names(pub Vec<String>);
impl Names {
    pub fn new(values: impl IntoIterator<Item = String>) -> Self {
        Self(values.into_iter().filter(|s| !s.is_empty() && !s.contains('\0')).collect())
    }
    pub fn has(&self, value: &str) -> bool { self.0.iter().any(|s| s == value) }
    pub fn toggle(&mut self, value: impl Into<String>) {
        let value = value.into();
        if let Some(i) = self.0.iter().position(|s| s == &value) { self.0.remove(i); }
        else if !value.is_empty() && !value.contains('\0') { self.0.push(value); }
    }
    pub fn list(&self) -> &[String] { &self.0 }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct Shortcuts {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub copy: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub paste: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub find: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub full_screen: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reconnect: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub previous_tab: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub next_tab: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub close_tab: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub connection_manager: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub new_tab: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub switch_tab: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub focus_command_bar: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub switch_left_panel: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub toggle_bottom_panel: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub split_right: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub split_down: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub zoom_pane: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub focus_pane_left: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub focus_pane_right: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub focus_pane_up: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub focus_pane_down: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub move_pane_left: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub move_pane_right: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub move_pane_up: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub move_pane_down: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Appearance { #[default] #[serde(rename = "")] System, Light, Dark }
impl Appearance {
    pub fn normal(self) -> Self { self }
}
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RightClick { #[default] Menu, Paste, Copy, CopyOrPaste, Ignore }

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(default, skip_serializing_if = "is_default")] pub language: String,
    #[serde(default, skip_serializing_if = "is_default")] pub appearance: String,
    #[serde(default, skip_serializing_if = "is_default")] pub sidebar_width: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub monitor_percent: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub terminal_percent: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub tree_width: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub monitor_hidden: Names,
    #[serde(default, skip_serializing_if = "is_default")] pub proc_list_percent: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub proc_fields_percent: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub net_list_percent: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub bottom_panel_hidden: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub bottom_panel_side: String,
    #[serde(default, skip_serializing_if = "is_default")] pub right_panel_width: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub monitor_side: String,
    #[serde(default, skip_serializing_if = "is_default")] pub right_monitor_percent: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub command_editor_shown: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub command_editor_width: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub command_editor_percent: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub command_editor_no_enter: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub command_editor_clear: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub no_auto_select_tab: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub minimize_to_tray: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub no_confirm_close: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub confirm_close_session: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub keep_alive_seconds: i64,
    #[serde(default, skip_serializing_if = "is_default")] pub ssh_agent: String,
    #[serde(default, skip_serializing_if = "is_default")] pub copy_on_select: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub right_click: String,
    #[serde(default, skip_serializing_if = "is_default")] pub no_link_click: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub wheel_lines: i64,
    #[serde(default, skip_serializing_if = "is_default")] pub shortcuts: Shortcuts,
    #[serde(default, skip_serializing_if = "is_default")] pub option_as_alt: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub term_backspace: String,
    #[serde(default, skip_serializing_if = "is_default")] pub term_delete: String,
    #[serde(default, skip_serializing_if = "is_default")] pub term_encoding: String,
    #[serde(default, skip_serializing_if = "is_default")] pub local_shell: String,
    #[serde(default, skip_serializing_if = "is_default")] pub term_font_family: String,
    #[serde(default, skip_serializing_if = "is_default")] pub term_font_size: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub term_line_height: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub term_font_weight: i64,
    #[serde(default, skip_serializing_if = "is_default")] pub term_no_ligatures: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub term_theme: String,
    #[serde(default, skip_serializing_if = "is_default")] pub term_background: String,
    #[serde(default, skip_serializing_if = "is_default")] pub term_background_fit: String,
    #[serde(default, skip_serializing_if = "is_default")] pub term_background_opacity: f32,
    #[serde(default, skip_serializing_if = "is_default")] pub download_dir: String,
    #[serde(default, skip_serializing_if = "is_default")] pub ask_download_dir: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub keep_manager_open: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub left_panel_page: String,
    #[serde(default, skip_serializing_if = "is_default")] pub connection_tree_expanded: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "is_default")] pub file_icon_theme: String,
    #[serde(default, skip_serializing_if = "is_default")] pub sftp_quick_delete: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub no_confirm_sftp_quick_delete: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub no_follow_terminal_dir: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub no_agent_icons: bool,
    #[serde(default, skip_serializing_if = "Value::is_null")] pub sync: Value,
    #[serde(default, skip_serializing_if = "is_default")] pub no_command_bar: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub no_command_bar_paths: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub no_command_bar_history: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub no_command_bar_commands: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub no_server_history: bool,
    #[serde(default, skip_serializing_if = "is_default")] pub geo_locations: String,
    #[serde(default, skip_serializing_if = "is_default")] pub geo_locations_v6: String,
    #[serde(default, skip_serializing_if = "is_default")] pub geo_online: bool,
    #[serde(flatten)] pub extra: Map<String, Value>,
}
impl Settings {
    pub fn keepalive_interval(&self) -> u64 {
        if self.keep_alive_seconds < 0 { 0 }
        else if self.keep_alive_seconds == 0 { DEFAULT_KEEPALIVE_SECONDS as u64 }
        else { self.keep_alive_seconds.min(MAX_KEEPALIVE_SECONDS) as u64 }
    }
    pub fn set_keepalive_interval(&mut self, seconds: i64) {
        self.keep_alive_seconds = if seconds <= 0 { KEEPALIVE_OFF }
            else if seconds == DEFAULT_KEEPALIVE_SECONDS { 0 }
            else { seconds.min(MAX_KEEPALIVE_SECONDS) };
    }
    pub fn load(root: impl AsRef<Path>) -> io::Result<Self> {
        let path = root.as_ref().join("settings.json");
        match fs::read(path) {
            Ok(data) => serde_json::from_slice(&data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }
    pub fn save(&self, root: impl AsRef<Path>) -> io::Result<()> {
        let path = root.as_ref().join("settings.json");
        atomic_write(&path, &serde_json::to_vec_pretty(self).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?)
    }
    pub fn appearance_normal(&self) -> &str {
        match self.appearance.as_str() { "light" => "light", "dark" => "dark", _ => "system" }
    }
    pub fn term_font_family(&self) -> &str {
        if self.term_font_family.is_empty() { DEFAULT_TERM_FONT_FAMILY } else { &self.term_font_family }
    }
    pub fn term_font_size(&self) -> f32 {
        if self.term_font_size <= 0.0 { DEFAULT_TERM_FONT_SIZE } else { self.term_font_size }
    }
    pub fn term_theme(&self) -> &str {
        if self.term_theme.is_empty() { DEFAULT_TERM_THEME } else { &self.term_theme }
    }
    pub fn background_opacity(&self) -> f32 {
        if self.term_background_opacity <= 0.0 { DEFAULT_BACKGROUND_OPACITY }
        else { self.term_background_opacity.clamp(1.0, 100.0) }
    }
}
pub fn config_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("FINALLYSHELL_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(path);
    }
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|v| PathBuf::from(v).join("Library/Application Support")).unwrap_or_else(|| PathBuf::from("."));
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|v| PathBuf::from(v).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("finallyshell")
}
pub fn geo_dir(root: impl AsRef<Path>) -> PathBuf { root.as_ref().join("geo") }
pub fn icon_themes_dir(root: impl AsRef<Path>) -> PathBuf { root.as_ref().join("icon-themes") }
fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".settings-{}.tmp", std::process::id()));
    fs::write(&tmp, data)?;
    #[cfg(windows)]
    if path.exists() { fs::remove_file(path)?; }
    if let Err(error) = fs::rename(&tmp, path) { let _ = fs::remove_file(&tmp); return Err(error); }
    Ok(())
}
