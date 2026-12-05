use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use tokio::sync::watch;

use crate::{
    config::Host,
    session::{ConnectionError, ConnectionManager},
    ssh::SshOptions,
    terminal_manager::{TerminalManager, TerminalManagerSnapshot},
};

/// Application-level state for one saved SSH profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplicationSessionStatus {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
    Disconnecting,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplicationSessionEvent {
    StateChanged {
        host_id: String,
        generation: u64,
        status: ApplicationSessionStatus,
    },
    Connected {
        host_id: String,
        generation: u64,
    },
    Disconnected {
        host_id: String,
        generation: u64,
    },
}

/// One connection attempt. Secrets remain transient and are never copied into
/// the host store or retained by the coordinator.
#[derive(Debug, Clone)]
pub struct ConnectRequest {
    pub host_id: String,
    pub secret: Option<String>,
    pub options: SshOptions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchConnectItem {
    pub host_id: String,
    pub result: Result<(), String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchConnectReport {
    pub items: Vec<BatchConnectItem>,
}

impl BatchConnectReport {
    pub fn succeeded(&self) -> usize {
        self.items.iter().filter(|item| item.result.is_ok()).count()
    }

    pub fn failed(&self) -> usize {
        self.items.len() - self.succeeded()
    }
}

/// Close confirmation is deliberately a decision model, not a UI dialog.
/// The caller presents one confirmation for the captured set, then invokes
/// close_confirmed; sessions opened after the snapshot are not included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseConfirmation {
    pub host_ids: Vec<String>,
}

#[derive(Debug, Clone)]
struct SessionRecord {
    generation: u64,
    status: ApplicationSessionStatus,
}

/// A cloneable cancellation handle that can be kept by a UI task while
/// ApplicationSessions is mutably borrowed by an in-flight connection.
#[derive(Clone)]
pub struct SessionCancelHandle {
    generation: Arc<AtomicU64>,
    signal: watch::Sender<u64>,
}

impl SessionCancelHandle {
    pub fn cancel(&self) {
        let next = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.signal.send_replace(next);
    }
}

/// Coordinates saved profiles with live SSH transports. The upstream app
/// opens "Connect all" entries one after another, serializing secret prompts;
/// this coordinator preserves that ordering and isolates each failure.
pub struct ApplicationSessions {
    records: BTreeMap<String, SessionRecord>,
    generations: BTreeMap<String, Arc<AtomicU64>>,
    cancellation: BTreeMap<String, watch::Sender<u64>>,
    terminals: BTreeMap<String, TerminalManager>,
    pending_terminal_snapshots: BTreeMap<String, TerminalManagerSnapshot>,
    events: Vec<ApplicationSessionEvent>,
}

impl Default for ApplicationSessions {
    fn default() -> Self {
        Self::new()
    }
}

impl ApplicationSessions {
    pub fn new() -> Self {
        Self {
            records: BTreeMap::new(),
            generations: BTreeMap::new(),
            cancellation: BTreeMap::new(),
            terminals: BTreeMap::new(),
            pending_terminal_snapshots: BTreeMap::new(),
            events: Vec::new(),
        }
    }

    pub fn status(&self, host_id: &str) -> ApplicationSessionStatus {
        self.records
            .get(host_id)
            .map(|record| record.status.clone())
            .unwrap_or(ApplicationSessionStatus::Disconnected)
    }

    pub fn generation(&self, host_id: &str) -> u64 {
        self.records.get(host_id).map_or(0, |record| record.generation)
    }

    pub fn drain_events(&mut self) -> Vec<ApplicationSessionEvent> {
        std::mem::take(&mut self.events)
    }

    /// Register or access the terminal-pane manager belonging to one SSH tab.
    /// The caller owns terminal rendering and output polling; this layer owns
    /// its lifetime and guarantees cleanup before the SSH transport closes.
    pub fn terminal_manager_mut(&mut self, host_id: &str) -> &mut TerminalManager {
        self.terminals.entry(host_id.to_owned()).or_default()
    }

    pub fn terminal_manager(&self, host_id: &str) -> Option<&TerminalManager> {
        self.terminals.get(host_id)
    }

    pub fn remove_terminal_manager(&mut self, host_id: &str) -> Option<TerminalManager> {
        self.terminals.remove(host_id)
    }

    fn generation_counter(&mut self, host_id: &str) -> Arc<AtomicU64> {
        self.generations
            .entry(host_id.to_owned())
            .or_insert_with(|| Arc::new(AtomicU64::new(0)))
            .clone()
    }

    /// Obtain before starting connect/reconnect; the handle remains usable
    /// from another task while the coordinator is awaiting network I/O.
    pub fn cancel_handle(&mut self, host_id: &str) -> SessionCancelHandle {
        let generation = self.generation_counter(host_id);
        let signal = self
            .cancellation
            .entry(host_id.to_owned())
            .or_insert_with(|| watch::channel(generation.load(Ordering::SeqCst)).0)
            .clone();
        SessionCancelHandle { generation, signal }
    }

    fn transition(
        &mut self,
        host_id: &str,
        generation: u64,
        status: ApplicationSessionStatus,
    ) {
        self.records.insert(
            host_id.to_owned(),
            SessionRecord {
                generation,
                status: status.clone(),
            },
        );
        self.events.push(ApplicationSessionEvent::StateChanged {
            host_id: host_id.to_owned(),
            generation,
            status,
        });
    }

    async fn connect_attempt(
        &mut self,
        manager: &mut ConnectionManager,
        request: ConnectRequest,
        reconnecting: bool,
    ) -> Result<(), ConnectionError> {
        let host_id = request.host_id.clone();
        let control = self.cancel_handle(&host_id);
        let counter = control.generation.clone();
        let generation = counter.fetch_add(1, Ordering::SeqCst) + 1;
        control.signal.send_replace(generation);
        let mut cancel_rx = control.signal.subscribe();
        self.transition(
            &host_id,
            generation,
            if reconnecting {
                ApplicationSessionStatus::Reconnecting
            } else {
                ApplicationSessionStatus::Connecting
            },
        );

        let attempt = manager.connect_host(
            &host_id,
            request.secret,
            request.options,
        );
        tokio::pin!(attempt);
        let result = tokio::select! {
            result = &mut attempt => result,
            changed = cancel_rx.changed() => {
                let _ = changed;
                Err(ConnectionError::Ssh("SSH connection attempt was cancelled".into()))
            }
        };

        if counter.load(Ordering::SeqCst) != generation {
            if result.is_ok() {
                let _ = manager.disconnect_host(&host_id).await;
            }
            let current_generation = counter.load(Ordering::SeqCst);
            self.transition(
                &host_id,
                current_generation,
                ApplicationSessionStatus::Disconnected,
            );
            return Err(ConnectionError::Ssh("stale SSH connection result discarded".into()));
        }

        match &result {
            Ok(()) => {
                self.transition(&host_id, generation, ApplicationSessionStatus::Connected);
                self.events.push(ApplicationSessionEvent::Connected {
                    host_id,
                    generation,
                });
            }
            Err(error) => self.transition(
                &host_id,
                generation,
                ApplicationSessionStatus::Failed(error.to_string()),
            ),
        }
        result
    }

    pub async fn connect(
        &mut self,
        manager: &mut ConnectionManager,
        request: ConnectRequest,
    ) -> Result<(), ConnectionError> {
        self.connect_attempt(manager, request, false).await
    }

    /// Connect a batch in the supplied order. This is intentionally
    /// sequential, matching FinalShell's prompt-safe "Connect all" workflow.
    pub async fn connect_batch(
        &mut self,
        manager: &mut ConnectionManager,
        requests: Vec<ConnectRequest>,
    ) -> BatchConnectReport {
        let mut report = BatchConnectReport::default();
        for request in requests {
            let host_id = request.host_id.clone();
            let result = self
                .connect_attempt(manager, request, false)
                .await
                .map_err(|error| error.to_string());
            report.items.push(BatchConnectItem { host_id, result });
        }
        report
    }

    /// Collect live hosts in a folder, visiting child folders before hosts
    /// in the current folder, as the upstream connection tree does.
    pub fn folder_host_ids(manager: &ConnectionManager, folder_id: &str) -> Vec<String> {
        fn walk(manager: &ConnectionManager, folder_id: &str, out: &mut Vec<String>) {
            for folder in manager.store().subfolders(folder_id) {
                walk(manager, &folder.id, out);
            }
            for host in manager.store().hosts_in(folder_id) {
                out.push(host.id.clone());
            }
        }
        let mut ids = Vec::new();
        if manager.store().folder(folder_id).is_some() {
            walk(manager, folder_id, &mut ids);
        }
        ids
    }

    /// Build a stable batch from selected host IDs, ignoring folders,
    /// duplicates, missing profiles and soft-deleted profiles.
    pub fn selected_host_ids(
        manager: &ConnectionManager,
        selected_ids: &[String],
    ) -> Vec<String> {
        let mut seen = BTreeSet::new();
        selected_ids
            .iter()
            .filter(|id| seen.insert((*id).clone()))
            .filter(|id| {
                manager
                    .store()
                    .host(id)
                    .is_some_and(|host| !host.deleted())
            })
            .cloned()
            .collect()
    }

    /// Explicit user-requested reconnect. There is no hidden retry loop:
    /// FinalShell's upstream reconnect action is user initiated.
    pub async fn reconnect(
        &mut self,
        manager: &mut ConnectionManager,
        request: ConnectRequest,
    ) -> Result<(), ConnectionError> {
        let host_id = request.host_id.clone();
        if let Some(terminals) = self.terminals.get_mut(&host_id) {
            if let Ok(Some(snapshot)) = terminals.suspend_for_reconnect().await {
                self.pending_terminal_snapshots.insert(host_id.clone(), snapshot);
            }
        }
        if manager.client(&host_id).is_some() {
            self.transition(
                &host_id,
                self.generation(&host_id),
                ApplicationSessionStatus::Disconnecting,
            );
            manager.disconnect_host(&host_id).await?;
        }
        self.connect_attempt(manager, request, true).await?;

        if let Some(snapshot) = self.pending_terminal_snapshots.get(&host_id).cloned() {
            let client = manager.client(&host_id).ok_or_else(|| {
                ConnectionError::Ssh("SSH connected without an installed client".into())
            })?;
            let terminals = self.terminals.entry(host_id.clone()).or_default();
            terminals.restore(client, &snapshot).await.map_err(|error| {
                ConnectionError::Ssh(format!(
                    "SSH reconnected, but terminal panes could not be restored: {error}"
                ))
            })?;
            self.pending_terminal_snapshots.remove(&host_id);
        }
        Ok(())
    }

    pub async fn disconnect(
        &mut self,
        manager: &mut ConnectionManager,
        host_id: &str,
    ) -> Result<bool, ConnectionError> {
        let control = self.cancel_handle(host_id);
        let counter = control.generation.clone();
        let generation = counter.fetch_add(1, Ordering::SeqCst) + 1;
        control.signal.send_replace(generation);
        self.transition(
            host_id,
            generation,
            ApplicationSessionStatus::Disconnecting,
        );
        if let Some(mut terminals) = self.terminals.remove(host_id) {
            terminals.close_all().await;
        }
        self.pending_terminal_snapshots.remove(host_id);
        let disconnected = manager.disconnect_host(host_id).await?;
        self.transition(
            host_id,
            generation,
            ApplicationSessionStatus::Disconnected,
        );
        self.events.push(ApplicationSessionEvent::Disconnected {
            host_id: host_id.to_owned(),
            generation,
        });
        Ok(disconnected)
    }

    pub async fn disconnect_all(
        &mut self,
        manager: &mut ConnectionManager,
    ) -> Result<(), ConnectionError> {
        let ids = manager.connected_ids().into_iter().map(str::to_owned).collect::<Vec<_>>();
        for id in &ids {
            let control = self.cancel_handle(id);
            let generation = control.generation.fetch_add(1, Ordering::SeqCst) + 1;
            control.signal.send_replace(generation);
            self.transition(id, generation, ApplicationSessionStatus::Disconnecting);
        }
        let mut first_error = None;
        for id in ids {
            if let Some(mut terminals) = self.terminals.remove(&id) {
                terminals.close_all().await;
            }
            self.pending_terminal_snapshots.remove(&id);
            if let Err(error) = manager.disconnect_host(&id).await
                && first_error.is_none()
            {
                first_error = Some(error);
            }
            let generation = self.generation(&id);
            self.transition(&id, generation, ApplicationSessionStatus::Disconnected);
            self.events.push(ApplicationSessionEvent::Disconnected {
                host_id: id,
                generation,
            });
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(())
    }

    /// Capture exactly the currently live SSH sessions for a single
    /// close-all confirmation. A caller can bypass this when confirmation
    /// is disabled; local terminals and blank tabs are outside this layer.
    pub fn close_confirmation(
        &self,
        manager: &ConnectionManager,
        confirm_before_close: bool,
    ) -> Option<CloseConfirmation> {
        if !confirm_before_close {
            return None;
        }
        let host_ids = self
            .records
            .iter()
            .filter(|(_, record)| matches!(
                record.status,
                ApplicationSessionStatus::Connected
                    | ApplicationSessionStatus::Connecting
                    | ApplicationSessionStatus::Reconnecting
            ))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        (!host_ids.is_empty()).then_some(CloseConfirmation { host_ids })
    }

    pub async fn close_confirmed(
        &mut self,
        manager: &mut ConnectionManager,
        confirmation: CloseConfirmation,
    ) -> Vec<(String, Result<bool, String>)> {
        let mut results = Vec::with_capacity(confirmation.host_ids.len());
        for host_id in confirmation.host_ids {
            let result = self
                .disconnect(manager, &host_id)
                .await
                .map_err(|error| error.to_string());
            results.push((host_id, result));
        }
        results
    }

    /// Soft deletion follows the manager's data contract. It does not
    /// silently close an active connection; permanent deletion remains
    /// guarded by ConnectionManager::remove_host until disconnected.
    pub fn soft_delete(
        &mut self,
        manager: &mut ConnectionManager,
        host_id: &str,
    ) -> Result<bool, ConnectionError> {
        manager.soft_delete_host(host_id)
    }

    pub fn restore(
        &mut self,
        manager: &mut ConnectionManager,
        host_id: &str,
    ) -> Result<bool, ConnectionError> {
        manager.restore_host(host_id)
    }

    pub fn profile<'a>(manager: &'a ConnectionManager, host_id: &str) -> Option<&'a Host> {
        manager.store().host(host_id)
    }
}
