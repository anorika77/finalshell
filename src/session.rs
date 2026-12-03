use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    config::{
        AUTH_AGENT, AUTH_KEY, AUTH_KEYBOARD_INTERACTIVE, AUTH_PASSWORD, ConfigError, Host, Store,
    },
    importer::{
        FinalShellEntry, ImportDuplicate, ImportPreview, ImportProblem, ImportProblemReason,
        ImportSourceKind, SshConfigImportDiagnostic, SshConfigImportPreview, parse_ssh_config,
    },
    ssh::{SshClient, SshCredentials, SshError, SshOptions},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionError {
    Config(String),
    Ssh(String),
    HostNotFound(String),
    HostDeleted(String),
    AlreadyConnected(String),
    HostStillConnected(String),
    MissingCredential(&'static str),
    KeyManager(String),
}

impl std::fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(message) | Self::Ssh(message) => f.write_str(message),
            Self::HostNotFound(id) => write!(f, "SSH host profile not found: {id}"),
            Self::HostDeleted(id) => write!(f, "SSH host profile is deleted: {id}"),
            Self::AlreadyConnected(id) => write!(f, "SSH host is already connected: {id}"),
            Self::HostStillConnected(id) => {
                write!(
                    f,
                    "disconnect SSH host before permanently removing it: {id}"
                )
            }
            Self::KeyManager(message) => f.write_str(message),
            Self::MissingCredential(kind) => {
                write!(f, "credential is required for SSH authentication: {kind}")
            }
        }
    }
}

impl std::error::Error for ConnectionError {}

impl From<ConfigError> for ConnectionError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error.to_string())
    }
}

impl From<SshError> for ConnectionError {
    fn from(error: SshError) -> Self {
        Self::Ssh(error.to_string())
    }
}

/// Table-import preview keeps passwords out of the persistent host configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct TableImportPreview {
    pub preview: ImportPreview,
    pub passwords: Vec<Option<String>>,
    pub problems: Vec<crate::table_import::TableProblem>,
}

impl TableImportPreview {
    fn from_parsed(parsed: crate::table_import::TableImport, existing: &[Host]) -> Self {
        let passwords = parsed
            .entries
            .iter()
            .map(|entry| entry.password.clone())
            .collect();
        let entries = parsed
            .entries
            .into_iter()
            .map(|entry| FinalShellEntry {
                host: entry.host,
                folders: entry.folders,
                needs_key: false,
            })
            .collect();
        Self {
            preview: ImportPreview::new(entries, existing),
            passwords,
            problems: parsed.problems,
        }
    }
}

/// Outcome of applying a connection import preview.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportApplyReport {
    pub imported_ids: Vec<String>,
    pub skipped_duplicates: usize,
    pub skipped_unselected: usize,
    pub failed_problems: usize,
    pub skipped_problems: usize,
}

impl ImportApplyReport {
    pub fn imported_count(&self) -> usize {
        self.imported_ids.len()
    }
}

/// Saved SSH profiles and live connections. Secrets are supplied at connect time only.
pub struct ConnectionManager {
    config_path: PathBuf,
    store: Store,
    clients: BTreeMap<String, SshClient>,
}

impl ConnectionManager {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let config_path = path.into();
        let store = Store::load(&config_path)?;
        Ok(Self {
            config_path,
            store,
            clients: BTreeMap::new(),
        })
    }

    pub fn from_store(path: impl Into<PathBuf>, store: Store) -> Self {
        Self {
            config_path: path.into(),
            store,
            clients: BTreeMap::new(),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn connected_ids(&self) -> Vec<&str> {
        self.clients.keys().map(String::as_str).collect()
    }

    pub fn client(&self, host_id: &str) -> Option<&SshClient> {
        self.clients.get(host_id)
    }

    /// Build a selectable import preview against the current live profiles.
    pub fn preview_import(&self, entries: Vec<FinalShellEntry>) -> ImportPreview {
        let existing = self
            .store
            .hosts
            .iter()
            .filter(|host| !host.deleted())
            .cloned()
            .collect::<Vec<_>>();
        ImportPreview::new(entries, &existing)
    }

    /// Apply only selected preview rows; duplicates are checked again at commit time.
    pub fn apply_import_preview(
        &mut self,
        preview: &ImportPreview,
    ) -> Result<Vec<String>, ConnectionError> {
        Ok(self.apply_import_preview_report(preview)?.imported_ids)
    }

    /// Apply a preview and return imported, skipped, and failed counts.
    pub fn apply_import_preview_report(
        &mut self,
        preview: &ImportPreview,
    ) -> Result<ImportApplyReport, ConnectionError> {
        let imported_ids = self.import_entries(preview.selected_entries())?;
        Ok(ImportApplyReport {
            imported_ids,
            skipped_duplicates: preview
                .rows
                .iter()
                .filter(|row| row.duplicate_of.is_some())
                .count(),
            skipped_unselected: preview
                .rows
                .iter()
                .filter(|row| row.duplicate_of.is_none() && !row.selected)
                .count(),
            failed_problems: preview.failed_problem_count(),
            skipped_problems: preview.skipped_problem_count(),
        })
    }

    /// Build a selectable OpenSSH preview while preserving ProxyJump aliases and diagnostics.
    pub fn preview_ssh_config(
        &self,
        text: &str,
        local_user: &str,
    ) -> Result<SshConfigImportPreview, ConnectionError> {
        let entries = crate::importer::parse_ssh_config(text, local_user)
            .map_err(|error| ConnectionError::Config(error.to_string()))?;
        let mut preview = self.preview_ssh_entries(entries);
        preview.preview.source = Some(ImportSourceKind::OpenSsh);
        preview.preview.source_path = Some("<memory>".into());
        preview
            .preview
            .problems
            .extend(preview.diagnostics.iter().map(|diagnostic| ImportProblem {
                location: diagnostic.host_alias.clone(),
                reason: ImportProblemReason::Unsupported,
                detail: diagnostic.message.clone(),
            }));
        Ok(preview)
    }

    /// Read an OpenSSH config file, expanding Include directives and exposing import diagnostics.
    pub fn preview_ssh_config_file(
        &self,
        path: impl AsRef<Path>,
        local_user: &str,
    ) -> Result<SshConfigImportPreview, ConnectionError> {
        let path = path.as_ref();
        let source_path = path.display().to_string();
        let mut diagnostics = Vec::new();
        let mut count = 0usize;
        let text = crate::importer::expand_ssh_config_file(path, 0, &mut count, &mut diagnostics)
            .map_err(|error| ConnectionError::Config(error.to_string()))?;
        let entries = parse_ssh_config(&text, local_user)
            .map_err(|error| ConnectionError::Config(error.to_string()))?;
        let mut preview = self.preview_ssh_entries(entries);
        preview.preview.source = Some(ImportSourceKind::OpenSsh);
        preview.preview.source_path = Some(source_path);
        for diagnostic in diagnostics {
            preview.diagnostics.push(SshConfigImportDiagnostic {
                host_alias: String::new(),
                message: format!(
                    "{}:{} [{}] {}",
                    diagnostic.file, diagnostic.line, diagnostic.kind, diagnostic.message
                ),
            });
        }
        Ok(preview)
    }

    fn preview_ssh_entries(
        &self,
        entries: Vec<crate::importer::SshConfigEntry>,
    ) -> SshConfigImportPreview {
        let existing = self
            .store
            .hosts
            .iter()
            .filter(|host| !host.deleted())
            .cloned()
            .collect::<Vec<_>>();
        let aliases = entries
            .iter()
            .map(|entry| entry.host.name.to_ascii_lowercase())
            .collect::<std::collections::BTreeSet<_>>();
        let mut diagnostics = Vec::new();
        for entry in &entries {
            if let Some(jump) = &entry.proxy_jump {
                let known = aliases.contains(&jump.to_ascii_lowercase())
                    || existing
                        .iter()
                        .any(|host| host.name.eq_ignore_ascii_case(jump));
                if !known {
                    diagnostics.push(SshConfigImportDiagnostic {
                        host_alias: entry.host.name.clone(),
                        message: format!("ProxyJump '{jump}' is unresolved; connection will be imported without a jump host"),
                    });
                }
            }
            if !entry.host.notes.is_empty() {
                diagnostics.push(SshConfigImportDiagnostic {
                    host_alias: entry.host.name.clone(),
                    message: entry.host.notes.clone(),
                });
            }
        }
        let proxy_jumps = entries
            .iter()
            .map(|entry| entry.proxy_jump.clone())
            .collect();
        let rows = entries
            .into_iter()
            .map(|entry| FinalShellEntry {
                host: entry.host,
                folders: Vec::new(),
                needs_key: false,
            })
            .collect();
        SshConfigImportPreview {
            preview: ImportPreview::new(rows, &existing),
            proxy_jumps,
            diagnostics,
        }
    }

    /// Apply selected OpenSSH rows and resolve ProxyJump only to selected or already-saved hosts.
    pub fn apply_ssh_config_preview(
        &mut self,
        preview: &SshConfigImportPreview,
    ) -> Result<Vec<String>, ConnectionError> {
        if preview.preview.rows.len() != preview.proxy_jumps.len() {
            return Err(ConnectionError::Config(
                "OpenSSH preview rows and ProxyJump metadata do not match".into(),
            ));
        }
        let previous = self.store.clone();
        let mut imported = Vec::new();
        let mut aliases = BTreeMap::<String, String>::new();
        let mut pending = Vec::<(String, String)>::new();
        let mut row_ids = vec![None; preview.preview.rows.len()];

        for (index, row) in preview.preview.rows.iter().enumerate() {
            let host = &row.entry.host;
            let existing = self
                .store
                .hosts
                .iter()
                .find(|candidate| {
                    !candidate.deleted()
                        && candidate.addr.eq_ignore_ascii_case(&host.addr)
                        && candidate.port_or_22() == host.port_or_22()
                        && candidate.user == host.user
                })
                .map(|candidate| candidate.id.clone());

            let id = if row.selected && row.duplicate_of.is_none() {
                if let Some(id) = existing {
                    id
                } else {
                    self.store.add(host.clone());
                    let id = self.store.hosts.last().expect("host just added").id.clone();
                    imported.push(id.clone());
                    id
                }
            } else {
                match &row.duplicate_of {
                    Some(ImportDuplicate::Existing(id)) => id.clone(),
                    Some(ImportDuplicate::Earlier(previous_index)) => row_ids
                        .get(*previous_index)
                        .and_then(Clone::clone)
                        .unwrap_or_default(),
                    None => String::new(),
                }
            };
            if !id.is_empty() {
                aliases.insert(host.name.to_ascii_lowercase(), id.clone());
                row_ids[index] = Some(id.clone());
                if row.selected
                    && let Some(jump) = &preview.proxy_jumps[index]
                {
                    pending.push((id, jump.clone()));
                }
            }
        }

        for (id, alias) in pending {
            let jump_id = aliases
                .get(&alias.to_ascii_lowercase())
                .cloned()
                .or_else(|| {
                    self.store
                        .hosts
                        .iter()
                        .find(|host| !host.deleted() && host.name.eq_ignore_ascii_case(&alias))
                        .map(|host| host.id.clone())
                });
            if let Some(jump_id) = jump_id.filter(|jump_id| jump_id != &id)
                && let Some(host) = self.store.host_mut(&id)
            {
                host.proxy = Some(crate::config::ProxyConfig {
                    kind: "jump".into(),
                    jump_host: jump_id,
                    ..Default::default()
                });
            }
        }

        if let Err(error) = self.save() {
            self.store = previous;
            return Err(error.into());
        }
        Ok(imported)
    }

    /// Backward-compatible one-shot OpenSSH import API.
    pub fn import_ssh_config(
        &mut self,
        text: &str,
        local_user: &str,
    ) -> Result<Vec<String>, ConnectionError> {
        let preview = self.preview_ssh_config(text, local_user)?;
        self.apply_ssh_config_preview(&preview)
    }

    /// Preview a FinalShell native connection directory before applying it.
    pub fn preview_finalshell_dir(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<ImportPreview, ConnectionError> {
        let path = path.as_ref();
        let entries = crate::importer::read_finalshell_dir(path)
            .map_err(|error| ConnectionError::Config(error.to_string()))?;
        Ok(self
            .preview_import(entries)
            .with_source(ImportSourceKind::FinalShell, path.display().to_string()))
    }

    /// Preview an Xshell session directory before applying it.
    pub fn preview_xshell(&self, path: impl AsRef<Path>) -> Result<ImportPreview, ConnectionError> {
        let path = path.as_ref();
        let entries = crate::importer::read_xshell(path)
            .map_err(|error| ConnectionError::Config(error.to_string()))?;
        Ok(self
            .preview_import(entries)
            .with_source(ImportSourceKind::Xshell, path.display().to_string()))
    }

    /// Preview a MobaXterm session file before applying it.
    pub fn preview_mobaxterm(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<ImportPreview, ConnectionError> {
        let path = path.as_ref();
        let entries = crate::importer::read_mobaxterm(path)
            .map_err(|error| ConnectionError::Config(error.to_string()))?;
        Ok(self
            .preview_import(entries)
            .with_source(ImportSourceKind::MobaXterm, path.display().to_string()))
    }

    /// Preview a SecureCRT configuration directory before applying it.
    pub fn preview_securecrt(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<ImportPreview, ConnectionError> {
        let path = path.as_ref();
        let entries = crate::importer::read_securecrt(path)
            .map_err(|error| ConnectionError::Config(error.to_string()))?;
        Ok(self
            .preview_import(entries)
            .with_source(ImportSourceKind::SecureCrt, path.display().to_string()))
    }

    /// Apply selected normalized import entries in one transaction.
    /// Duplicate targets are rechecked against the live store before insertion.
    fn import_entries_with_passwords(
        &mut self,
        entries: Vec<(FinalShellEntry, Option<String>)>,
    ) -> Result<Vec<(String, Option<String>)>, ConnectionError> {
        let previous = self.store.clone();
        let mut imported = Vec::new();
        let mut folders = BTreeMap::<String, String>::new();

        for (entry, password) in entries {
            let mut host = entry.host;
            if self.store.hosts.iter().any(|candidate| {
                !candidate.deleted()
                    && candidate.addr.eq_ignore_ascii_case(&host.addr)
                    && candidate.port_or_22() == host.port_or_22()
                    && candidate.user == host.user
            }) {
                continue;
            }

            let mut parent = String::new();
            for name in entry.folders {
                let key = format!("{parent}/{name}");
                parent = if let Some(id) = folders.get(&key) {
                    id.clone()
                } else {
                    let id = self
                        .store
                        .folders
                        .iter()
                        .find(|folder| folder.parent == parent && folder.name == name)
                        .map(|folder| folder.id.clone())
                        .unwrap_or_else(|| self.store.add_folder(name.clone(), parent.clone()));
                    folders.insert(key, id.clone());
                    id
                };
            }
            host.folder = parent;
            self.store.add(host);
            let id = self.store.hosts.last().expect("host added").id.clone();
            imported.push((id, password));
        }

        if let Err(error) = self.save() {
            self.store = previous;
            return Err(error.into());
        }
        Ok(imported)
    }

    fn import_entries(
        &mut self,
        entries: Vec<FinalShellEntry>,
    ) -> Result<Vec<String>, ConnectionError> {
        self.import_entries_with_passwords(entries.into_iter().map(|entry| (entry, None)).collect())
            .map(|rows| rows.into_iter().map(|(id, _)| id).collect())
    }

    /// Backward-compatible one-shot import; the same preview/apply path is used.
    pub fn import_finalshell_dir(
        &mut self,
        path: impl AsRef<Path>,
    ) -> Result<Vec<String>, ConnectionError> {
        let preview = self.preview_finalshell_dir(path)?;
        self.apply_import_preview(&preview)
    }

    pub fn import_xshell(
        &mut self,
        path: impl AsRef<Path>,
    ) -> Result<Vec<String>, ConnectionError> {
        let preview = self.preview_xshell(path)?;
        self.apply_import_preview(&preview)
    }

    pub fn import_mobaxterm(
        &mut self,
        path: impl AsRef<Path>,
    ) -> Result<Vec<String>, ConnectionError> {
        let preview = self.preview_mobaxterm(path)?;
        self.apply_import_preview(&preview)
    }

    pub fn import_securecrt(
        &mut self,
        path: impl AsRef<Path>,
    ) -> Result<Vec<String>, ConnectionError> {
        let preview = self.preview_securecrt(path)?;
        self.apply_import_preview(&preview)
    }

    pub fn preview_table_import(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<TableImportPreview, ConnectionError> {
        let path = path.as_ref();
        let parsed = crate::table_import::read_table(path).map_err(ConnectionError::Config)?;
        let existing = self
            .store
            .hosts
            .iter()
            .filter(|host| !host.deleted())
            .cloned()
            .collect::<Vec<_>>();
        let mut preview = TableImportPreview::from_parsed(parsed, &existing);
        preview.preview.source = Some(ImportSourceKind::Table);
        preview.preview.source_path = Some(path.display().to_string());
        preview.preview.problems = preview
            .problems
            .iter()
            .map(|problem| ImportProblem {
                location: format!("row {}", problem.row),
                reason: match problem.reason {
                    "bad-port" => ImportProblemReason::BadPort,
                    "too-many-rows" => ImportProblemReason::TooManyRows,
                    "no-host" => ImportProblemReason::NoHost,
                    _ => ImportProblemReason::Broken,
                },
                detail: problem.detail.clone(),
            })
            .collect();
        Ok(preview)
    }

    pub fn apply_table_import_preview(
        &mut self,
        preview: &TableImportPreview,
    ) -> Result<Vec<(String, Option<String>)>, ConnectionError> {
        let entries = preview
            .preview
            .selected_indices()
            .into_iter()
            .map(|index| {
                (
                    preview.preview.rows[index].entry.clone(),
                    preview.passwords.get(index).cloned().flatten(),
                )
            })
            .collect();
        self.import_entries_with_passwords(entries)
    }

    pub fn import_table(
        &mut self,
        path: impl AsRef<Path>,
    ) -> Result<Vec<(String, Option<String>)>, ConnectionError> {
        let preview = self.preview_table_import(path)?;
        self.apply_table_import_preview(&preview)
    }

    pub fn save(&self) -> Result<(), ConfigError> {
        self.store.save(&self.config_path)
    }

    pub fn add_host(&mut self, host: Host) -> Result<String, ConnectionError> {
        self.store.add(host);
        let id = self
            .store
            .hosts
            .last()
            .expect("host was just added")
            .id
            .clone();
        if let Err(error) = self.save() {
            self.store.remove(&id);
            return Err(error.into());
        }
        Ok(id)
    }

    pub fn update_host(&mut self, host_id: &str, mut updated: Host) -> Result<(), ConnectionError> {
        let Some(existing) = self.store.host(host_id) else {
            return Err(ConnectionError::HostNotFound(host_id.into()));
        };
        if existing.deleted() {
            return Err(ConnectionError::HostDeleted(host_id.into()));
        }
        updated.id = host_id.into();
        let previous = existing.clone();
        *self.store.host_mut(host_id).expect("host exists") = updated;
        if let Err(error) = self.save() {
            *self.store.host_mut(host_id).expect("host exists") = previous;
            return Err(error.into());
        }
        Ok(())
    }

    pub fn add_folder(
        &mut self,
        name: impl Into<String>,
        parent: impl Into<String>,
    ) -> Result<String, ConnectionError> {
        let id = self.store.add_folder(name, parent);
        if let Err(error) = self.save() {
            self.store.remove_folder(&id);
            return Err(error.into());
        }
        Ok(id)
    }

    pub fn remove_folder(&mut self, folder_id: &str) -> Result<bool, ConnectionError> {
        let previous = self.store.clone();
        if !self.store.remove_folder(folder_id) {
            return Ok(false);
        }
        if let Err(error) = self.save() {
            self.store = previous;
            return Err(error.into());
        }
        Ok(true)
    }

    pub fn soft_delete_host(&mut self, host_id: &str) -> Result<bool, ConnectionError> {
        let previous = self.store.clone();
        if !self.store.soft_delete(host_id, utc_timestamp()) {
            return Ok(false);
        }
        if let Err(error) = self.save() {
            self.store = previous;
            return Err(error.into());
        }
        Ok(true)
    }

    pub fn restore_host(&mut self, host_id: &str) -> Result<bool, ConnectionError> {
        let previous = self.store.clone();
        if !self.store.restore(host_id) {
            return Ok(false);
        }
        if let Err(error) = self.save() {
            self.store = previous;
            return Err(error.into());
        }
        Ok(true)
    }

    pub fn remove_host(&mut self, host_id: &str) -> Result<bool, ConnectionError> {
        if self.clients.contains_key(host_id) {
            return Err(ConnectionError::HostStillConnected(host_id.into()));
        }
        let previous = self.store.clone();
        if !self.store.remove(host_id) {
            return Ok(false);
        }
        if let Err(error) = self.save() {
            self.store = previous;
            return Err(error.into());
        }
        Ok(true)
    }

    pub async fn connect_host(
        &mut self,
        host_id: &str,
        secret: Option<String>,
        options: SshOptions,
    ) -> Result<(), ConnectionError> {
        if self.clients.contains_key(host_id) {
            return Err(ConnectionError::AlreadyConnected(host_id.into()));
        }
        let host = self
            .store
            .host(host_id)
            .cloned()
            .ok_or_else(|| ConnectionError::HostNotFound(host_id.into()))?;
        if host.deleted() {
            return Err(ConnectionError::HostDeleted(host_id.into()));
        }

        let credentials = match host.auth.as_str() {
            AUTH_PASSWORD => SshCredentials::Password(
                secret.ok_or(ConnectionError::MissingCredential("password"))?,
            ),
            AUTH_KEY => {
                if host.key_path.is_empty() {
                    return Err(ConnectionError::MissingCredential("private key path"));
                }
                SshCredentials::PrivateKey {
                    path: PathBuf::from(&host.key_path),
                    passphrase: secret,
                }
            }
            AUTH_AGENT | AUTH_KEYBOARD_INTERACTIVE => SshCredentials::KeyboardInteractive,
            kind => {
                return Err(ConnectionError::Ssh(
                    SshError::UnsupportedAuthentication(kind.into()).to_string(),
                ));
            }
        };

        let client = SshClient::connect(&host, credentials, options).await?;
        let previous_store = self.store.clone();
        self.clients.insert(host_id.into(), client);
        self.store.mark_connected(host_id, utc_timestamp());
        if let Err(error) = self.save() {
            self.store = previous_store;
            if let Some(client) = self.clients.remove(host_id) {
                let _ = client.disconnect().await;
            }
            return Err(error.into());
        }
        Ok(())
    }

    /// Connect using a key held in the platform credential store. The
    /// private key never needs a persistent path or a host-profile field.
    pub async fn connect_host_using_key<B: crate::keystore::SecretBackend>(
        &mut self,
        host_id: &str,
        key_manager: &crate::key_manager::KeyManager<B>,
        key_id: &str,
        options: SshOptions,
    ) -> Result<(), ConnectionError> {
        if self.clients.contains_key(host_id) {
            return Err(ConnectionError::AlreadyConnected(host_id.into()));
        }
        let host = self.store.host(host_id).cloned()
            .ok_or_else(|| ConnectionError::HostNotFound(host_id.into()))?;
        if host.deleted() {
            return Err(ConnectionError::HostDeleted(host_id.into()));
        }
        if host.auth != AUTH_KEY {
            return Err(ConnectionError::Config("selected profile does not use SSH private-key authentication".into()));
        }
        let credentials = key_manager.credentials(key_id)
            .map_err(|e| ConnectionError::KeyManager(e.to_string()))?;
        let client = SshClient::connect(&host, credentials, options).await?;
        let previous_store = self.store.clone();
        self.clients.insert(host_id.into(), client);
        self.store.mark_connected(host_id, utc_timestamp());
        if let Err(error) = self.save() {
            self.store = previous_store;
            if let Some(client) = self.clients.remove(host_id) {
                let _ = client.disconnect().await;
            }
            return Err(error.into());
        }
        Ok(())
    }

    pub async fn disconnect_host(&mut self, host_id: &str) -> Result<bool, ConnectionError> {
        let Some(client) = self.clients.remove(host_id) else {
            return Ok(false);
        };
        client.disconnect().await?;
        Ok(true)
    }

    pub async fn disconnect_all(&mut self) {
        for (_, client) in std::mem::take(&mut self.clients) {
            let _ = client.disconnect().await;
        }
    }
}

fn utc_timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (seconds / 86_400) as i64;
    let day_seconds = seconds % 86_400;
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    let hour = day_seconds / 3_600;
    let minute = (day_seconds % 3_600) / 60;
    let second = day_seconds % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AUTH_PASSWORD;

    #[test]
    fn utc_timestamp_is_rfc3339() {
        let value = utc_timestamp();
        assert_eq!(value.len(), 20);
        assert!(value.ends_with('Z'));
        assert_eq!(&value[4..5], "-");
        assert_eq!(&value[7..8], "-");
    }

    #[test]
    fn profile_crud_persists_and_preserves_rollback_contract() {
        let dir = std::env::temp_dir().join(format!(
            "finalshell-session-{}",
            utc_timestamp().replace([':', '-'], "")
        ));
        let path = dir.join("hosts.json");
        let mut manager = ConnectionManager::from_store(&path, Store::default());
        let id = manager
            .add_host(Host {
                name: "Production".into(),
                addr: "example.com".into(),
                user: "root".into(),
                auth: AUTH_PASSWORD.into(),
                ..Host::default()
            })
            .unwrap();
        assert!(manager.store().host(&id).is_some());
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("example.com"));
        assert!(!saved.contains("password-secret"));
        manager
            .update_host(
                &id,
                Host {
                    name: "Updated".into(),
                    ..Host::default()
                },
            )
            .unwrap();
        assert_eq!(manager.store().host(&id).unwrap().name, "Updated");
        assert!(manager.soft_delete_host(&id).unwrap());
        assert!(manager.store().host(&id).unwrap().deleted());
        assert!(manager.restore_host(&id).unwrap());
        assert!(manager.remove_host(&id).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
