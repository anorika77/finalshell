use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use crate::config::{AUTH_KEY, AUTH_PASSWORD, Host};

#[derive(Debug, Clone, PartialEq)]
pub struct SshConfigEntry {
    pub host: Host,
    pub proxy_jump: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportError(pub String);

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ImportError {}

pub fn read_ssh_config(
    path: impl AsRef<Path>,
    local_user: &str,
) -> Result<Vec<SshConfigEntry>, ImportError> {
    let mut diagnostics = Vec::new();
    let mut count = 0usize;
    let text = expand_ssh_config_file(path.as_ref(), 0, &mut count, &mut diagnostics)?;
    let mut entries = parse_ssh_config(&text, local_user)?;
    for diagnostic in diagnostics {
        if let Some(entry) = entries.first_mut() {
            if !entry.host.notes.is_empty() {
                entry.host.notes.push('\n');
            }
            entry.host.notes.push_str(&format!(
                "{}:{} [{}] {}",
                diagnostic.file, diagnostic.line, diagnostic.kind, diagnostic.message
            ));
        }
    }
    Ok(entries)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshConfigReadDiagnostic {
    pub file: String,
    pub line: usize,
    pub kind: String,
    pub message: String,
}

const SSH_INCLUDE_DEPTH: usize = 16;
const SSH_INCLUDE_FILES: usize = 256;

/// Expand Include directives in place, preserving the surrounding Host/Match scope.
pub(crate) fn expand_ssh_config_file(
    path: &Path,
    depth: usize,
    count: &mut usize,
    diagnostics: &mut Vec<SshConfigReadDiagnostic>,
) -> Result<String, ImportError> {
    if depth > SSH_INCLUDE_DEPTH || *count >= SSH_INCLUDE_FILES {
        diagnostics.push(SshConfigReadDiagnostic {
            file: path.display().to_string(),
            line: 0,
            kind: "ssh-include-limit".into(),
            message: "OpenSSH Include depth/file limit reached".into(),
        });
        return Ok(String::new());
    }
    *count += 1;
    let text =
        fs::read_to_string(path).map_err(|e| ImportError(format!("{}: {e}", path.display())))?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let mut output = String::new();
    for (index, raw) in text.lines().enumerate() {
        let (key, args) = match fields(raw) {
            Ok(value) => value,
            Err(error) => {
                diagnostics.push(SshConfigReadDiagnostic {
                    file: path.display().to_string(),
                    line: index + 1,
                    kind: "ssh-line".into(),
                    message: error,
                });
                output.push_str(raw);
                output.push('\n');
                continue;
            }
        };
        if key != "include" {
            output.push_str(raw);
            output.push('\n');
            continue;
        }
        for arg in args {
            let expanded = if arg == "~" {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(PathBuf::from)
                    .unwrap_or_default()
            } else if let Some(rest) = arg.strip_prefix("~/").or_else(|| arg.strip_prefix(r"~\")) {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(PathBuf::from)
                    .unwrap_or_default()
                    .join(rest)
            } else {
                PathBuf::from(&arg)
            };
            let pattern = if expanded.is_absolute() {
                expanded
            } else {
                base.join(expanded)
            };
            let matches = ssh_config_glob(&pattern);
            if matches.is_empty() {
                diagnostics.push(SshConfigReadDiagnostic {
                    file: path.display().to_string(),
                    line: index + 1,
                    kind: "ssh-include-missing".into(),
                    message: format!("Include pattern matched no files: {arg}"),
                });
            }
            for child in matches {
                if depth >= SSH_INCLUDE_DEPTH || *count >= SSH_INCLUDE_FILES {
                    diagnostics.push(SshConfigReadDiagnostic {
                        file: path.display().to_string(),
                        line: index + 1,
                        kind: "ssh-include-limit".into(),
                        message: "OpenSSH Include depth/file limit reached".into(),
                    });
                    break;
                }
                match expand_ssh_config_file(&child, depth + 1, count, diagnostics) {
                    Ok(contents) => {
                        output.push_str("__ssh_include_begin__\n");
                        output.push_str(&contents);
                        output.push_str("__ssh_include_end__\n");
                    }
                    Err(error) => diagnostics.push(SshConfigReadDiagnostic {
                        file: child.display().to_string(),
                        line: 0,
                        kind: "ssh-include-read".into(),
                        message: error.to_string(),
                    }),
                }
            }
        }
    }
    Ok(output)
}

fn ssh_config_glob(pattern: &Path) -> Vec<PathBuf> {
    use std::path::Component;
    let mut paths = vec![PathBuf::new()];
    for component in pattern.components() {
        match component {
            Component::Prefix(prefix) => {
                paths[0] = PathBuf::from(prefix.as_os_str());
            }
            Component::RootDir => {
                for path in &mut paths {
                    path.push(std::path::MAIN_SEPARATOR.to_string());
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                for path in &mut paths {
                    path.push("..");
                }
            }
            Component::Normal(part) => {
                let part = part.to_string_lossy().into_owned();
                if part.contains('*') || part.contains('?') {
                    let mut next = Vec::new();
                    for parent in &paths {
                        let dir = if parent.as_os_str().is_empty() {
                            Path::new(".")
                        } else {
                            parent
                        };
                        if let Ok(items) = fs::read_dir(dir) {
                            for item in items.flatten() {
                                let name = item.file_name().to_string_lossy().into_owned();
                                if glob_match(
                                    &part.to_ascii_lowercase(),
                                    &name.to_ascii_lowercase(),
                                ) {
                                    next.push(parent.join(name));
                                }
                            }
                        }
                    }
                    paths = next;
                } else {
                    for path in &mut paths {
                        path.push(&part);
                    }
                }
            }
        }
    }
    paths.retain(|path| path.is_file());
    paths.sort();
    paths
}

/// Parse useful connection settings from OpenSSH client configuration.
/// Include and Match blocks are not expanded; no secret is imported.
pub fn parse_ssh_config(text: &str, local_user: &str) -> Result<Vec<SshConfigEntry>, ImportError> {
    #[derive(Default, Clone)]
    struct Settings {
        hostname: Option<String>,
        port: Option<u16>,
        user: Option<String>,
        identity: Option<String>,
        proxy_jump: Option<String>,
        proxy_command: Option<String>,
    }

    let mut aliases = Vec::<String>::new();
    let mut lines = Vec::<(String, String, Vec<String>)>::new();
    let mut patterns: Vec<String> = Vec::new();
    let mut in_match = false;
    let mut scope_stack: Vec<(Vec<String>, bool)> = Vec::new();
    let mut parser_notes = Vec::<String>::new();

    for (index, raw) in text.lines().enumerate() {
        let (key, args) =
            fields(raw).map_err(|e| ImportError(format!("line {}: {e}", index + 1)))?;
        if key.is_empty() {
            continue;
        }
        match key.as_str() {
            "__ssh_include_begin__" => {
                scope_stack.push((patterns.clone(), in_match));
            }
            "__ssh_include_end__" => {
                if let Some((saved_patterns, saved_match)) = scope_stack.pop() {
                    patterns = saved_patterns;
                    in_match = saved_match;
                }
            }
            "host" => {
                in_match = false;
                patterns = args.clone();
                if args.is_empty() {
                    parser_notes.push(format!(
                        "line {}: Host directive has no patterns",
                        index + 1
                    ));
                } else if args.iter().all(|value| value.contains(['*', '?', '!'])) {
                    parser_notes.push(format!(
                        "line {}: Host block contains patterns only",
                        index + 1
                    ));
                }
                for name in args {
                    if !name.chars().any(|ch| matches!(ch, '*' | '?' | '!'))
                        && !aliases.iter().any(|a| a.eq_ignore_ascii_case(&name))
                    {
                        aliases.push(name);
                    }
                }
            }
            "match" => {
                in_match = true;
                parser_notes.push(format!(
                    "line {}: Match block was skipped (unsupported condition)",
                    index + 1
                ));
            }
            _ if in_match => {}
            "include" => parser_notes.push(format!(
                "line {}: Include is expanded only when reading a config file",
                index + 1
            )),
            "port" => {
                if let Some(value) = args.first() {
                    if value.parse::<u16>().is_ok_and(|port| port > 0) {
                        lines.push((key, value.clone(), patterns.clone()));
                    } else {
                        parser_notes
                            .push(format!("line {}: invalid Port value '{value}'", index + 1));
                    }
                }
            }
            "hostname" | "user" | "identityfile" | "proxyjump" | "proxycommand" => {
                if let Some(value) = args.first() {
                    lines.push((key, value.clone(), patterns.clone()));
                }
            }
            _ => {}
        }
    }

    if aliases.is_empty() {
        return Err(ImportError(
            "SSH config contains no named Host entries".into(),
        ));
    }

    let mut out = Vec::new();
    for alias in aliases {
        let mut settings = Settings::default();
        for (key, value, conditions) in &lines {
            if !matches_host(&alias, conditions) {
                continue;
            }
            match key.as_str() {
                "hostname" if settings.hostname.is_none() => {
                    settings.hostname = Some(value.clone());
                }
                "port" if settings.port.is_none() => {
                    if let Ok(port) = value.parse::<u16>()
                        && port > 0
                    {
                        settings.port = Some(port);
                    }
                }
                "user" if settings.user.is_none() => {
                    settings.user = Some(value.clone());
                }
                "identityfile" if settings.identity.is_none() => {
                    settings.identity = Some(value.clone());
                }
                "proxyjump"
                    if settings.proxy_jump.is_none() && settings.proxy_command.is_none() =>
                {
                    settings.proxy_jump = Some(value.clone());
                }
                "proxycommand"
                    if settings.proxy_jump.is_none() && settings.proxy_command.is_none() =>
                {
                    settings.proxy_command = Some(value.clone());
                }
                _ => {}
            }
        }

        let port = settings.port.unwrap_or(22);
        let addr = settings
            .hostname
            .map(|value| expand_identity(&value, &alias, &alias, local_user, local_user, port))
            .unwrap_or_else(|| alias.clone());
        let user = settings
            .user
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| local_user.to_owned());
        let mut host = Host {
            name: alias.clone(),
            addr: addr.clone(),
            user: user.clone(),
            port,
            auth: AUTH_PASSWORD.into(),
            ..Host::default()
        };

        if let Some(identity) = settings
            .identity
            .filter(|value| !value.eq_ignore_ascii_case("none"))
        {
            host.auth = AUTH_KEY.into();
            host.key_path = expand_identity(&identity, &alias, &addr, &user, local_user, port);
            if host.key_path.contains('%') {
                host.notes = "IdentityFile contains unsupported %-tokens".into();
            }
        }

        let proxy_jump = settings
            .proxy_jump
            .filter(|value| !value.eq_ignore_ascii_case("none"))
            .map(|value| value.split(',').next_back().unwrap_or("").trim().to_owned())
            .filter(|value| !value.is_empty());
        if settings
            .proxy_command
            .is_some_and(|value| !value.eq_ignore_ascii_case("none"))
        {
            if !host.notes.is_empty() {
                host.notes.push_str("; ");
            }
            host.notes
                .push_str("ProxyCommand was not imported (custom commands are unsupported)");
        }
        out.push(SshConfigEntry { host, proxy_jump });
    }

    let mut seen = BTreeSet::new();
    out.retain(|entry| seen.insert(entry.host.name.to_ascii_lowercase()));
    if !parser_notes.is_empty()
        && let Some(first) = out.first_mut()
    {
        if !first.host.notes.is_empty() {
            first.host.notes.push_str("; ");
        }
        first.host.notes.push_str(&parser_notes.join("; "));
    }
    Ok(out)
}

fn expand_identity(
    value: &str,
    alias: &str,
    addr: &str,
    user: &str,
    local_user: &str,
    port: u16,
) -> String {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    let mut path = value
        .replace("%d", &home)
        .replace("%u", local_user)
        .replace("%h", addr)
        .replace("%r", user)
        .replace("%n", alias)
        .replace("%p", &port.to_string());
    if path == "~" {
        path = home;
    } else if let Some(rest) = path.strip_prefix("~/") {
        path = Path::new(&home).join(rest).to_string_lossy().into_owned();
    }
    path.replace("%%", "%")
}

fn matches_host(name: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return true;
    }
    let mut positive = false;
    for pattern in patterns {
        let (negative, pattern) = pattern
            .strip_prefix('!')
            .map(|value| (true, value))
            .unwrap_or((false, pattern.as_str()));
        if glob_match(&pattern.to_ascii_lowercase(), &name.to_ascii_lowercase()) {
            if negative {
                return false;
            }
            positive = true;
        }
    }
    positive
}

fn glob_match(pattern: &str, value: &str) -> bool {
    let (pattern, value) = (pattern.as_bytes(), value.as_bytes());
    let (mut i, mut j, mut star, mut retry) = (0, 0, None, 0);
    while j < value.len() {
        if i < pattern.len() && (pattern[i] == b'?' || pattern[i] == value[j]) {
            i += 1;
            j += 1;
        } else if i < pattern.len() && pattern[i] == b'*' {
            star = Some(i);
            i += 1;
            retry = j;
        } else if let Some(position) = star {
            retry += 1;
            i = position + 1;
            j = retry;
        } else {
            return false;
        }
    }
    while i < pattern.len() && pattern[i] == b'*' {
        i += 1;
    }
    i == pattern.len()
}

fn fields(line: &str) -> Result<(String, Vec<String>), String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok((String::new(), Vec::new()));
    }
    let split = line.find([' ', '\t', '=']).unwrap_or(line.len());
    let key = line[..split].to_ascii_lowercase();
    let mut rest = line[split..].trim_start();
    if let Some(value) = rest.strip_prefix('=') {
        rest = value.trim_start();
    }

    let mut args = Vec::new();
    let mut value = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = rest.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if ch == '\\' && chars.peek().is_some_and(|next| *next == q || *next == '\\') {
                value.push(chars.next().unwrap());
            } else {
                value.push(ch);
            }
        } else {
            match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    started = true;
                }
                ' ' | '\t' => {
                    if started {
                        args.push(std::mem::take(&mut value));
                        started = false;
                    }
                }
                '#' if !started => break,
                '\\' if chars
                    .peek()
                    .is_some_and(|next| *next == ' ' || *next == '"' || *next == '\'') =>
                {
                    value.push(chars.next().unwrap());
                    started = true;
                }
                _ => {
                    value.push(ch);
                    started = true;
                }
            }
        }
    }
    if quote.is_some() {
        return Err("unclosed quote".into());
    }
    if started {
        args.push(value);
    }
    Ok((key, args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hosts_globals_patterns_and_first_value_wins() {
        let input = r#"
            User global
            Port 2200
            Host *
              IdentityFile ~/.ssh/id_ed25519
            Host prod-*
              HostName %h.internal
              User deploy
              Port 2222
            Host prod-db !prod-db-old
              HostName db.internal
              ProxyJump bastion
            Host prod-db-old
              HostName old.internal
        "#;
        let entries = parse_ssh_config(input, "local").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].host.name, "prod-db");
        assert_eq!(entries[0].host.addr, "prod-db.internal");
        assert_eq!(entries[0].host.port, 2200);
        assert_eq!(entries[0].host.user, "global");
        assert_eq!(entries[0].proxy_jump.as_deref(), Some("bastion"));
    }

    #[test]
    fn imports_alias_and_jump_without_importing_passwords() {
        let input = "Host bastion\n HostName bastion.example\n User ops\nHost app\n HostName app.example\n ProxyJump bastion\n";
        let entries = parse_ssh_config(input, "local").unwrap();
        assert_eq!(entries[0].host.addr, "bastion.example");
        assert_eq!(entries[1].proxy_jump.as_deref(), Some("bastion"));
        assert_eq!(entries[1].host.auth, AUTH_PASSWORD);
    }

    #[test]
    fn rejects_configs_without_named_hosts_and_bad_quotes() {
        assert!(parse_ssh_config("Host *\n User root\n", "u").is_err());
        assert!(parse_ssh_config("Host a\n User \"oops\n", "u").is_err());
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FinalShellEntry {
    pub host: Host,
    pub folders: Vec<String>,
    pub needs_key: bool,
}

/// A shared, selectable preview for all import sources.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportPreviewRow {
    pub entry: FinalShellEntry,
    pub selected: bool,
    pub duplicate_of: Option<ImportDuplicate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportDuplicate {
    Existing(String),
    Earlier(usize),
}

/// The origin of an import preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportSourceKind {
    FinalShell,
    Xshell,
    SecureCrt,
    MobaXterm,
    OpenSsh,
    Table,
}

/// A source-level problem retained for the preview and final import report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportProblem {
    pub location: String,
    pub reason: ImportProblemReason,
    pub detail: String,
}

/// Whether a source problem represents a failure or an intentional skip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportProblemReason {
    Broken,
    Unreadable,
    TooLarge,
    NoHost,
    NotSsh,
    Deleted,
    Unsupported,
    BadPort,
    TooManyRows,
}

impl ImportProblemReason {
    pub fn failed(self) -> bool {
        !matches!(self, Self::NotSsh | Self::Deleted)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImportPreview {
    pub rows: Vec<ImportPreviewRow>,
    pub source: Option<ImportSourceKind>,
    pub source_path: Option<String>,
    pub problems: Vec<ImportProblem>,
}

impl ImportPreview {
    pub fn with_source(
        mut self,
        source: ImportSourceKind,
        path: impl Into<String>,
    ) -> Self {
        self.source = Some(source);
        self.source_path = Some(path.into());
        self
    }

    pub fn failed_problem_count(&self) -> usize {
        self.problems.iter().filter(|p| p.reason.failed()).count()
    }

    pub fn skipped_problem_count(&self) -> usize {
        self.problems.iter().filter(|p| !p.reason.failed()).count()
    }
}

impl ImportPreview {
    pub fn new(entries: Vec<FinalShellEntry>, existing: &[Host]) -> Self {
        let mut rows: Vec<ImportPreviewRow> = Vec::with_capacity(entries.len());
        for entry in entries {
            let duplicate_of = existing
                .iter()
                .find(|host| host.deleted_at.is_empty() && same_import_target(host, &entry.host))
                .map(|host| ImportDuplicate::Existing(host.id.clone()))
                .or_else(|| {
                    rows.iter()
                        .position(|row| same_import_target(&row.entry.host, &entry.host))
                        .map(ImportDuplicate::Earlier)
                });
            rows.push(ImportPreviewRow {
                selected: duplicate_of.is_none(),
                entry,
                duplicate_of,
            });
        }
        Self {
            rows,
            source: None,
            source_path: None,
            problems: Vec::new(),
        }
    }

    pub fn selected_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| row.selected && row.duplicate_of.is_none())
            .count()
    }

    pub fn set_all(&mut self, selected: bool) {
        for row in &mut self.rows {
            row.selected = selected && row.duplicate_of.is_none();
        }
    }

    pub fn set_selected(&mut self, index: usize, selected: bool) -> bool {
        let Some(row) = self.rows.get_mut(index) else {
            return false;
        };
        row.selected = selected && row.duplicate_of.is_none();
        true
    }

    pub fn selected_indices(&self) -> Vec<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                (row.selected && row.duplicate_of.is_none()).then_some(index)
            })
            .collect()
    }

    pub fn selected_entries(&self) -> Vec<FinalShellEntry> {
        self.selected_indices()
            .into_iter()
            .map(|index| self.rows[index].entry.clone())
            .collect()
    }
}

/// OpenSSH preview keeps ProxyJump aliases aligned with selectable rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshConfigImportDiagnostic {
    pub host_alias: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SshConfigImportPreview {
    pub preview: ImportPreview,
    /// ProxyJump alias for each preview row, in the same order.
    pub proxy_jumps: Vec<Option<String>>,
    /// Import limitations that should be shown alongside the preview.
    pub diagnostics: Vec<SshConfigImportDiagnostic>,
}

fn same_import_target(left: &Host, right: &Host) -> bool {
    let left_port = if left.port == 0 { 22 } else { left.port };
    let right_port = if right.port == 0 { 22 } else { right.port };
    left.addr.eq_ignore_ascii_case(&right.addr)
        && left_port == right_port
        && left.user == right.user
}

/// Read FinalShell's native data directory or an exported connection folder.
/// Encrypted passwords and private-key material are deliberately never imported.
pub fn read_finalshell_dir(path: impl AsRef<Path>) -> Result<Vec<FinalShellEntry>, ImportError> {
    use serde_json::Value;
    let root = path.as_ref();
    let conn = if root.join("conn").is_dir() {
        root.join("conn")
    } else {
        root.to_path_buf()
    };
    if !conn.is_dir() {
        return Err(ImportError(format!(
            "{} is not a directory",
            conn.display()
        )));
    }
    fn text(v: Option<&Value>) -> String {
        match v {
            Some(Value::String(s)) => s.trim().to_owned(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    }
    fn number(v: Option<&Value>) -> i64 {
        text(v).parse().unwrap_or(0)
    }
    #[allow(clippy::too_many_arguments)]
    fn walk(
        dir: &Path,
        root: &Path,
        folders: &[String],
        out: &mut Vec<FinalShellEntry>,
        count: &mut usize,
    ) -> Result<(), ImportError> {
        let mut names = folders.to_vec();
        let folder_file = dir.join("folder.json");
        if let Ok(bytes) = fs::read(&folder_file) {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if number(v.get("delete_time")) != 0 {
                    return Ok(());
                }
                let name = text(v.get("name"));
                if !name.is_empty() {
                    names.push(name);
                }
            }
        } else if dir != root
            && let Some(name) = dir.file_name().and_then(|n| n.to_str())
        {
            names.push(name.to_owned());
        }
        let entries =
            fs::read_dir(dir).map_err(|e| ImportError(format!("{}: {e}", dir.display())))?;
        for item in entries {
            let item = item.map_err(|e| ImportError(e.to_string()))?;
            let p = item.path();
            if p.is_dir() {
                if names.len() < 16 {
                    walk(&p, root, &names, out, count)?;
                }
                continue;
            }
            if !p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().ends_with("_connect_config.json"))
            {
                continue;
            }
            *count += 1;
            if *count > 10000 {
                return Err(ImportError("FinalShell import exceeds 10000 files".into()));
            }
            let data = fs::read(&p).map_err(|e| ImportError(format!("{}: {e}", p.display())))?;
            if data.len() > 1 << 20 {
                continue;
            }
            let value: Value = match serde_json::from_slice(&data) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let rows: Vec<Value> = value.as_array().cloned().unwrap_or_else(|| vec![value]);
            for row in rows {
                if number(row.get("delete_time")) != 0 {
                    continue;
                }
                let typ = number(row.get("conection_type"));
                if typ != 0 && typ != 100 {
                    continue;
                }
                let addr = text(row.get("host"));
                if addr.is_empty() {
                    continue;
                }
                let auth_type = number(row.get("authentication_type"));
                let needs_key = auth_type == 2
                    || (auth_type != 1 && !text(row.get("secret_key_id")).is_empty());
                let port = number(row.get("port"));
                let host = Host {
                    name: text(row.get("name")),
                    addr,
                    port: if (1..=65535).contains(&port) && port != 22 {
                        port as u16
                    } else {
                        0
                    },
                    user: text(row.get("user_name")),
                    auth: if needs_key {
                        AUTH_KEY.into()
                    } else {
                        AUTH_PASSWORD.into()
                    },
                    notes: text(row.get("description")),
                    ..Host::default()
                };
                out.push(FinalShellEntry {
                    host,
                    folders: names.clone(),
                    needs_key,
                });
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    let mut count = 0;
    walk(&conn, &conn, &[], &mut out, &mut count)?;
    if out.is_empty() {
        return Err(ImportError(
            "no SSH connections found in FinalShell data".into(),
        ));
    }
    Ok(out)
}

/// Read Xshell session files (.xsh) from a Sessions directory or one file.
/// Passwords and Xshell's private key store are intentionally not imported.
pub fn read_xshell(path: impl AsRef<Path>) -> Result<Vec<FinalShellEntry>, ImportError> {
    fn decode(bytes: &[u8]) -> String {
        if bytes.starts_with(&[0xff, 0xfe]) {
            let words = bytes[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|v| u16::from_le_bytes(*v))
                .collect::<Vec<_>>();
            return String::from_utf16_lossy(&words);
        }
        if bytes.starts_with(&[0xfe, 0xff]) {
            let words = bytes[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|v| u16::from_be_bytes(*v))
                .collect::<Vec<_>>();
            return String::from_utf16_lossy(&words);
        }
        if let Ok(s) = std::str::from_utf8(bytes) {
            return s.to_owned();
        }
        encoding_rs::GBK.decode(bytes).0.into_owned()
    }

    fn parse(name: String, folders: Vec<String>, bytes: &[u8]) -> Option<FinalShellEntry> {
        let text = decode(bytes);
        let mut section = String::new();
        let mut values = std::collections::BTreeMap::<String, String>::new();
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_ascii_lowercase();
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            if matches!(
                section.as_str(),
                "connection" | "connection:authentication" | "connection:proxy"
            ) && matches!(
                key.as_str(),
                "host"
                    | "port"
                    | "protocol"
                    | "description"
                    | "username"
                    | "method"
                    | "userkey"
                    | "proxy"
                    | "firewall"
            ) {
                values.insert(format!("{section}:{key}"), value.trim().to_owned());
            }
        }
        let protocol = values
            .get("connection:protocol")
            .map(String::as_str)
            .unwrap_or("SSH");
        if !protocol.to_ascii_uppercase().starts_with("SSH") {
            return None;
        }
        let addr = values.get("connection:host")?.trim().to_owned();
        if addr.is_empty() {
            return None;
        }
        let method = values
            .get("connection:authentication:method")
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_default();
        let user_key = values
            .get("connection:authentication:userkey")
            .is_some_and(|s| !s.is_empty());
        let needs_key =
            method == "1" || method.contains("PUBLICKEY") || (method.is_empty() && user_key);
        let port = values
            .get("connection:port")
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|p| *p > 0 && *p != 22)
            .unwrap_or(0);
        let host = Host {
            name,
            addr,
            port,
            user: values
                .get("connection:authentication:username")
                .cloned()
                .unwrap_or_default(),
            auth: if needs_key {
                AUTH_KEY.into()
            } else {
                AUTH_PASSWORD.into()
            },
            notes: values
                .get("connection:description")
                .cloned()
                .unwrap_or_default(),
            ..Host::default()
        };
        Some(FinalShellEntry {
            host,
            folders,
            needs_key,
        })
    }

    fn walk(
        dir: &Path,
        folders: &[String],
        out: &mut Vec<FinalShellEntry>,
        count: &mut usize,
    ) -> Result<(), ImportError> {
        for item in fs::read_dir(dir).map_err(|e| ImportError(format!("{}: {e}", dir.display())))? {
            let item = item.map_err(|e| ImportError(e.to_string()))?;
            let path = item.path();
            if path.is_dir() {
                if folders.len() < 16 {
                    let mut next = folders.to_vec();
                    next.push(item.file_name().to_string_lossy().into_owned());
                    walk(&path, &next, out, count)?;
                }
                continue;
            }
            if !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("xsh"))
            {
                continue;
            }
            *count += 1;
            if *count > 10000 {
                return Err(ImportError("Xshell import exceeds 10000 files".into()));
            }
            let bytes =
                fs::read(&path).map_err(|e| ImportError(format!("{}: {e}", path.display())))?;
            if bytes.len() > 1 << 20 {
                continue;
            }
            let name = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if let Some(entry) = parse(name, folders.to_vec(), &bytes) {
                out.push(entry);
            }
        }
        Ok(())
    }

    let path = path.as_ref();
    let mut out = Vec::new();
    let mut count = 0;
    if path.is_file() {
        let bytes = fs::read(path).map_err(|e| ImportError(format!("{}: {e}", path.display())))?;
        let name = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if let Some(entry) = parse(name, Vec::new(), &bytes) {
            out.push(entry);
        }
    } else {
        let root = if path.join("Sessions").is_dir() {
            path.join("Sessions")
        } else {
            path.to_path_buf()
        };
        walk(&root, &[], &mut out, &mut count)?;
    }
    if out.is_empty() {
        return Err(ImportError("no SSH sessions found in Xshell data".into()));
    }
    Ok(out)
}

/// Read MobaXterm INI or exported session files; encrypted passwords are skipped.
/// The format is shared by MobaXterm.ini, .mxtsessions exports and .moba sessions.
pub fn read_mobaxterm(path: impl AsRef<Path>) -> Result<Vec<FinalShellEntry>, ImportError> {
    let path = path.as_ref();
    let bytes = fs::read(path).map_err(|e| ImportError(format!("{}: {e}", path.display())))?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(ImportError("MobaXterm file exceeds 8 MiB".into()));
    }
    let text = decode_mobaxterm_text(&bytes);

    let mut out = Vec::new();
    let mut folder = Vec::<String>::new();
    let mut bookmarks = false;
    let mut header = true;
    let mut pending = Vec::<(String, String)>::new();

    let flush = |pending: &mut Vec<(String, String)>,
                 folders: &[String],
                 out: &mut Vec<FinalShellEntry>| {
        for (raw_name, value) in pending.drain(..) {
            let parts = value.split('#').collect::<Vec<_>>();
            if parts.len() < 3 {
                continue;
            }
            let fields = parts[2].split('%').map(moba_unescape).collect::<Vec<_>>();
            let field = |n: usize| fields.get(n).map(String::as_str).unwrap_or("");
            if (!field(0).is_empty() && field(0) != "0") || field(1).trim().is_empty() {
                continue;
            }

            let name = moba_unescape(&raw_name).trim().to_owned();
            let addr = field(1).trim().to_owned();
            let port = field(2)
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0 && *p != 22)
                .unwrap_or(0);
            let user = if field(3) == "<default>" {
                String::new()
            } else {
                field(3).trim().to_owned()
            };
            let comment = parts
                .get(5)
                .map(|v| moba_unescape(v).trim().to_owned())
                .unwrap_or_default();
            let mut notes = comment;

            // Gateways and proxies are not represented by the common host
            // profile yet. Keep an explicit warning instead of silently
            // turning these sessions into direct connections.
            let has_jump = !field(8).trim_matches('|').trim().is_empty();
            let proxy_type = field(19).trim();
            if has_jump {
                append_import_note(
                    &mut notes,
                    "MobaXterm jump host settings were not imported; this host connects directly.",
                );
            } else if !proxy_type.is_empty() && proxy_type != "0" {
                append_import_note(
                    &mut notes,
                    "MobaXterm proxy settings were not imported; this host connects directly.",
                );
            }

            let mut host = Host {
                name,
                addr,
                port,
                user,
                auth: AUTH_PASSWORD.into(),
                notes,
                ..Host::default()
            };
            let key_path = moba_key_path(field(14));
            let mut needs_key = false;
            if !key_path.is_empty() {
                host.auth = AUTH_KEY.into();
                if is_windows_path(&key_path) && !cfg!(windows) {
                    // The path belongs to the Windows machine that ran
                    // MobaXterm, not this host. Ask the user to select it.
                    needs_key = true;
                } else {
                    host.key_path = key_path;
                }
            }
            out.push(FinalShellEntry {
                host,
                folders: folders.to_vec(),
                needs_key,
            });
        }
    };

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            flush(&mut pending, &folder, &mut out);
            let section = line[1..line.len() - 1].trim();
            bookmarks = is_mobaxterm_bookmarks_section(section);
            header = false;
            folder.clear();
            continue;
        }
        if !bookmarks && !header {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if bookmarks && key.eq_ignore_ascii_case("SubRep") {
            folder = value
                .split('\\')
                .map(|s| moba_unescape(s).trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            continue;
        }
        if bookmarks && key.eq_ignore_ascii_case("ImgNum") {
            continue;
        }
        if header && value.matches('#').count() < 2 {
            continue;
        }
        if !key.is_empty() {
            pending.push((key.to_owned(), value.trim().to_owned()));
        }
    }
    flush(&mut pending, &folder, &mut out);

    if out.is_empty() {
        return Err(ImportError(
            "no SSH sessions found in MobaXterm file".into(),
        ));
    }
    out.sort_by(|a, b| {
        let folder_order = a
            .folders
            .iter()
            .map(|s| s.to_lowercase())
            .cmp(b.folders.iter().map(|s| s.to_lowercase()));
        folder_order.then_with(|| a.host.name.to_lowercase().cmp(&b.host.name.to_lowercase()))
    });
    Ok(out)
}

fn decode_mobaxterm_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        return String::from_utf16_lossy(
            &rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect::<Vec<_>>(),
        );
    }
    if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        return String::from_utf16_lossy(
            &rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect::<Vec<_>>(),
        );
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => encoding_rs::GBK.decode(bytes).0.into_owned(),
    }
}

fn moba_unescape(value: &str) -> String {
    value
        .replace("__PTVIRG__", ";")
        .replace("__DBLQUO__", "\"")
        .replace("__PIPE__", "|")
        .replace("__PERCENT__", "%")
        .replace("__DIEZE__", "#")
}

fn is_mobaxterm_bookmarks_section(name: &str) -> bool {
    if !name
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Bookmarks"))
    {
        return false;
    }
    let suffix = &name[9..];
    if suffix.is_empty() {
        true
    } else {
        suffix
            .strip_prefix('_')
            .is_some_and(|n| !n.is_empty() && n.parse::<u32>().is_ok())
    }
}

fn moba_key_path(path: &str) -> String {
    let path = if let Some(rest) = path.strip_prefix("_CurrentDrive_") {
        if rest.starts_with('\\') || rest.starts_with('/') {
            format!("C:{rest}")
        } else {
            path.to_owned()
        }
    } else {
        path.to_owned()
    };
    path.replace("_CurrentDrive_", "C")
}

fn is_windows_path(path: &str) -> bool {
    path.starts_with("\\\\")
        || (path.len() >= 2
            && path.as_bytes()[1] == b':'
            && path.as_bytes()[0].is_ascii_alphabetic())
}

fn append_import_note(notes: &mut String, note: &str) {
    if !notes.is_empty() {
        notes.push_str("\n\n");
    }
    notes.push_str(note);
}

/// Parse one SecureCRT session file. Secret/password fields are ignored.
fn parse_securecrt_session(
    text: &str,
    name: &str,
    folders: Vec<String>,
    config_dir: &Path,
    global_key: &str,
) -> Option<FinalShellEntry> {
    let mut strings = BTreeMap::<String, String>::new();
    let mut numbers = BTreeMap::<String, u32>::new();
    let mut descriptions = Vec::<String>::new();
    let mut list_left = 0usize;
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim_end_matches('\r');
        if line.starts_with(' ') || line.starts_with('\t') {
            if list_left > 0 {
                descriptions.push(line[1..].to_owned());
                list_left -= 1;
            }
            continue;
        }
        list_left = 0;
        let b = line.as_bytes();
        if b.len() < 4 || b[1] != b':' || b[2] != b'"' {
            continue;
        }
        let Some((key, value)) = line[3..].split_once("\"=") else {
            continue;
        };
        let value = value.trim();
        match b[0] {
            b'S' if matches!(
                key,
                "Protocol Name"
                    | "Hostname"
                    | "Username"
                    | "Identity Filename V2"
                    | "Identity Filename"
                    | "SSH2 Authentications V2"
            ) =>
            {
                strings.insert(key.to_owned(), value.to_owned());
            }
            b'D' if matches!(key, "[SSH2] Port" | "[SSH1] Port" | "Use Global Public Key") => {
                if let Ok(v) = u32::from_str_radix(value, 16) {
                    numbers.insert(key.to_owned(), v);
                }
            }
            b'Z' if key == "Description" => {
                list_left = usize::from_str_radix(value, 16).unwrap_or(1000).min(1000);
            }
            _ => {}
        }
    }
    let protocol = strings
        .get("Protocol Name")
        .map(String::as_str)
        .unwrap_or("")
        .to_ascii_uppercase();
    if !protocol.is_empty() && protocol != "SSH1" && protocol != "SSH2" {
        return None;
    }
    let addr = strings.get("Hostname")?.trim();
    if addr.is_empty() {
        return None;
    }
    let mut host = Host {
        name: name.to_owned(),
        addr: addr.to_owned(),
        user: strings.get("Username").cloned().unwrap_or_default(),
        auth: AUTH_PASSWORD.into(),
        notes: descriptions.join("\n").trim().to_owned(),
        ..Host::default()
    };
    let port_key = if protocol == "SSH1" {
        "[SSH1] Port"
    } else {
        "[SSH2] Port"
    };
    if let Some(port) = numbers
        .get(port_key)
        .copied()
        .filter(|p| *p > 0 && *p <= 65535 && *p != 22)
    {
        host.port = port as u16;
    }
    let own_key = strings
        .get("Identity Filename V2")
        .or_else(|| strings.get("Identity Filename"))
        .map(String::as_str)
        .unwrap_or("");
    let use_global = numbers.get("Use Global Public Key").copied().unwrap_or(0) != 0;
    let key = if use_global || own_key.is_empty() {
        global_key
    } else {
        own_key
    };
    let methods = strings
        .get("SSH2 Authentications V2")
        .map(String::as_str)
        .unwrap_or("");
    let mut key_first = None;
    let mut password_first = None;
    for (i, m) in methods.split(',').enumerate() {
        match m.trim().to_ascii_lowercase().as_str() {
            "publickey" if key_first.is_none() => key_first = Some(i),
            "password" if password_first.is_none() => password_first = Some(i),
            _ => {}
        }
    }
    let prefers_key = key_first.is_some() && password_first.is_none_or(|p| key_first.unwrap() < p);
    let mut needs_key = false;
    if !key.is_empty() && (use_global || own_key.is_empty() || prefers_key) {
        let mut path = key.split("::").next().unwrap_or("").trim().to_owned();
        if path.to_ascii_lowercase().ends_with(".pub") {
            path.truncate(path.len() - 4);
        }
        let var = "$".to_owned() + "{VDS_CONFIG_PATH}";
        if path
            .to_ascii_lowercase()
            .starts_with(&var.to_ascii_lowercase())
        {
            path = config_dir
                .join(path[var.len()..].trim_start_matches(['/', '\\']))
                .to_string_lossy()
                .into_owned();
        }
        let foreign_windows = path.len() >= 3
            && path.as_bytes()[1] == b':'
            && matches!(path.as_bytes()[2], b'\\' | b'/')
            && !cfg!(windows);
        if path.contains(r"${") || foreign_windows || (path.starts_with(r"\\") && !cfg!(windows)) {
            needs_key = true;
            path.clear();
        }
        host.auth = AUTH_KEY.into();
        host.key_path = path;
    } else if (use_global || own_key.is_empty()) && prefers_key {
        host.auth = AUTH_KEY.into();
        needs_key = true;
    }
    Some(FinalShellEntry {
        host,
        folders,
        needs_key,
    })
}

/// Read SecureCRT's Config directory, Sessions directory, or a selected session folder.
pub fn read_securecrt(path: impl AsRef<Path>) -> Result<Vec<FinalShellEntry>, ImportError> {
    let chosen = path.as_ref();
    let sessions = if chosen.join("Sessions").is_dir() {
        chosen.join("Sessions")
    } else {
        chosen.to_path_buf()
    };
    let mut ancestor = sessions.as_path();
    let mut config_dir = PathBuf::new();
    while let Some(parent) = ancestor.parent() {
        if ancestor
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("Sessions"))
        {
            config_dir = parent.to_path_buf();
            break;
        }
        ancestor = parent;
    }
    let global_key = fs::read_to_string(config_dir.join("SSH2.ini"))
        .ok()
        .map(|s| {
            let mut found = String::new();
            for line in s.lines() {
                if line.starts_with("S:\"Identity Filename V2\"=")
                    || line.starts_with("S:\"Identity Filename\"=")
                {
                    found = line
                        .split_once("\"=")
                        .map(|(_, v)| v.trim().to_owned())
                        .unwrap_or_default();
                    if !found.is_empty() {
                        break;
                    }
                }
            }
            found
        })
        .unwrap_or_default();
    #[allow(clippy::too_many_arguments)]
    fn walk(
        dir: &Path,
        root: &Path,
        config: &Path,
        global: &str,
        depth: usize,
        root_level: bool,
        out: &mut Vec<FinalShellEntry>,
        count: &mut usize,
    ) -> Result<(), ImportError> {
        if depth > 16 {
            return Ok(());
        }
        let mut items = fs::read_dir(dir)
            .map_err(|e| ImportError(format!("{}: {e}", dir.display())))?
            .filter_map(Result::ok)
            .collect::<Vec<_>>();
        items.sort_by_key(|e| e.file_name());
        for item in items {
            let p = item.path();
            let name = item.file_name().to_string_lossy().into_owned();
            if item.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                walk(&p, root, config, global, depth + 1, false, out, count)?;
                continue;
            }
            if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("ini"))
                || name.eq_ignore_ascii_case("__FolderData__.ini")
                || (root_level && name.eq_ignore_ascii_case("Default.ini"))
            {
                continue;
            }
            *count += 1;
            if *count > 10_000 {
                return Err(ImportError(
                    "SecureCRT session limit exceeded (10000)".into(),
                ));
            }
            let meta =
                fs::metadata(&p).map_err(|e| ImportError(format!("{}: {e}", p.display())))?;
            if meta.len() > 1024 * 1024 {
                continue;
            }
            let text =
                fs::read_to_string(&p).map_err(|e| ImportError(format!("{}: {e}", p.display())))?;
            let rel = p.strip_prefix(root).unwrap_or(&p);
            let folders = rel
                .parent()
                .map(|v| {
                    v.components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            if let Some(entry) = parse_securecrt_session(
                &text,
                p.file_stem().unwrap_or_default().to_string_lossy().as_ref(),
                folders,
                config,
                global,
            ) {
                out.push(entry);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    let mut count = 0;
    walk(
        &sessions,
        &sessions,
        &config_dir,
        &global_key,
        0,
        true,
        &mut out,
        &mut count,
    )?;
    if out.is_empty() {
        return Err(ImportError(format!(
            "{}: no SecureCRT SSH sessions found",
            sessions.display()
        )));
    }
    Ok(out)
}

#[cfg(test)]
mod import_preview_tests {
    use super::*;

    fn entry(name: &str, addr: &str, port: u16, user: &str) -> FinalShellEntry {
        FinalShellEntry {
            host: Host {
                name: name.into(),
                addr: addr.into(),
                port,
                user: user.into(),
                ..Host::default()
            },
            folders: Vec::new(),
            needs_key: false,
        }
    }

    #[test]
    fn preview_deduplicates_existing_and_source_rows_and_controls_selection() {
        let existing = Host {
            id: "present".into(),
            addr: "EXAMPLE.com".into(),
            port: 22,
            user: "ops".into(),
            ..Host::default()
        };
        let mut preview = ImportPreview::new(
            vec![
                entry("present", "example.com", 0, "ops"),
                entry("first", "new.example", 22, "root"),
                entry("duplicate", "NEW.example", 0, "root"),
                entry("different-user", "new.example", 22, "admin"),
            ],
            &[existing],
        );
        assert_eq!(preview.selected_count(), 2);
        assert_eq!(
            preview.rows[0].duplicate_of,
            Some(ImportDuplicate::Existing("present".into()))
        );
        assert_eq!(
            preview.rows[2].duplicate_of,
            Some(ImportDuplicate::Earlier(1))
        );
        assert!(preview.set_selected(0, true));
        assert_eq!(preview.selected_count(), 2);
        assert_eq!(
            preview
                .selected_entries()
                .iter()
                .map(|e| e.host.name.as_str())
                .collect::<Vec<_>>(),
            ["first", "different-user"]
        );
        preview.set_all(false);
        assert_eq!(preview.selected_count(), 0);
        preview.set_all(true);
        assert_eq!(preview.selected_count(), 2);
    }
}

#[cfg(test)]
mod mobaxterm_tests {
    use super::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn sample_path() -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "finalshell-moba-{}-{nonce}.mxtsessions",
            std::process::id()
        ))
    }

    #[test]
    fn imports_bookmarks_folders_keys_and_unsupported_routes() {
        let path = sample_path();
        let text = concat!(
            "[Bookmarks]\nSubRep=Production\n",
            "zeta= #109#0%192.0.2.2%2222%ops%%-1%-1%%%%%0%0%0%_CurrentDrive_:\\keys\\id_ed25519%%-1%0%0%0%%1080%%0%0%1%%0%%%%0%-1%-1%0%%%0%#font#10#0#0#-1#15#x#x#x#0#-1#0%%xterm#-1#0#colors#80#24#0#1#-1#<none>%%0#0#-1#-1#0#comment#-1\n",
            "app= #109#0%192.0.2.3%22%app%%-1%-1%%jump.example.com__PIPE__gw.example.com%22__PIPE__22%ops__PIPE__root%0%0%0%%__PIPE__%-1%0%0%0%%1080%%0%0%1%%0%%%%0%-1%-1%0%%%0%#font#10#0#0#-1#15#x#x#x#0#-1#0%%xterm#-1#0#colors#80#24#0#1#-1#<none>%%0#0#-1#-1#0#jumped#-1\n",
            "alpha= #109#0%192.0.2.1%22%<default>%%-1%-1%%%%%0%0%0%%%-1%0%0%0%%1080%%0%0%1%%0%%%%0%-1%-1%0%%%0%#font#10#0#0#-1#15#x#x#x#0#-1#0%%xterm#-1#0#colors#80#24#0#1#-1#<none>%%0#0#-1#-1#0#note__DIEZE__1__PTVIRG__ok#-1\n",
            "[Passwords]\nignored=#109#0%198.51.100.1\n",
            "[Bookmarks_2]\nSubRep=Production\\Databases\n",
            "db= #109#0%db.example.com%5022%postgres%%%%%%%%%%%%%%0%0%0%%%-1%0%0%0%%1080%%0%0%1%%0%%%%0%-1%-1%0%%%0%#font#10#0#0#-1#15#x#x#x#0#-1#0%%xterm#-1#0#colors#80#24#0#1#-1#<none>%%0#0#-1#-1#0#primary#-1\n"
        );
        fs::write(&path, text).unwrap();
        let entries = read_mobaxterm(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert!(entries.windows(2).all(|pair| {
            let left = (
                pair[0]
                    .folders
                    .iter()
                    .map(|s| s.to_lowercase())
                    .collect::<Vec<_>>(),
                pair[0].host.name.to_lowercase(),
            );
            let right = (
                pair[1]
                    .folders
                    .iter()
                    .map(|s| s.to_lowercase())
                    .collect::<Vec<_>>(),
                pair[1].host.name.to_lowercase(),
            );
            left <= right
        }));
        let by_name = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.host.name == name)
                .unwrap()
        };
        assert_eq!(by_name("alpha").host.user, "");
        assert_eq!(by_name("zeta").host.auth, AUTH_KEY);
        if cfg!(windows) {
            assert!(!by_name("zeta").needs_key);
            assert!(by_name("zeta").host.key_path.ends_with("id_ed25519"));
        } else {
            assert!(by_name("zeta").needs_key && by_name("zeta").host.key_path.is_empty());
        }
        assert!(
            by_name("app")
                .host
                .notes
                .contains("jump host settings were not imported")
        );
        assert_eq!(by_name("db").folders, ["Production", "Databases"]);
    }

    #[test]
    fn decodes_utf16_and_gbk_and_recognizes_bookmark_sections() {
        let utf16 = "[Bookmarks]\nSubRep=实验室\n";
        let mut bytes = vec![0xff, 0xfe];
        for unit in utf16.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_mobaxterm_text(&bytes), utf16);
        assert!(is_mobaxterm_bookmarks_section("Bookmarks"));
        assert!(is_mobaxterm_bookmarks_section("bookmarks_12"));
        assert!(!is_mobaxterm_bookmarks_section("Bookmarks_x"));
        assert!(!is_mobaxterm_bookmarks_section("Bookmarks1"));
        assert_eq!(moba_unescape("note__DIEZE__1__PTVIRG__ok"), "note#1;ok");
        let (gbk, _, _) = encoding_rs::GBK.encode("实验室");
        assert_eq!(decode_mobaxterm_text(&gbk), "实验室");
        assert!(is_windows_path(r"C:\keys\id_rsa"));
        assert!(is_windows_path(r"\\nas\keys\id_rsa"));
        assert!(!is_windows_path("/home/user/.ssh/id_rsa"));
    }
}

#[cfg(test)]
mod ssh_include_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn expands_glob_includes_and_preserves_host_scope() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("finalshell-ssh-include-{nonce}"));
        fs::create_dir_all(root.join("config.d")).unwrap();
        fs::write(
            root.join("config"),
            "Host app\n Include config.d/*.conf\n ProxyJump bastion\n",
        )
        .unwrap();
        fs::write(
            root.join("config.d/a.conf"),
            "Host app\n HostName app.internal\n",
        )
        .unwrap();
        fs::write(
            root.join("config.d/b.conf"),
            "Host bastion\n HostName bastion.internal\n",
        )
        .unwrap();
        let entries = read_ssh_config(root.join("config"), "local").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].host.name, "app");
        assert_eq!(entries[0].host.addr, "app.internal");
        assert_eq!(entries[0].proxy_jump.as_deref(), Some("bastion"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preserves_proxy_command_as_an_explicit_import_note() {
        let entries = parse_ssh_config("Host app\n ProxyCommand nc %h %p\n", "local").unwrap();
        assert!(
            entries[0]
                .host
                .notes
                .contains("ProxyCommand was not imported")
        );
    }
}
