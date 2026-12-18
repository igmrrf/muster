//! Job 1 wiring: the [`SyncHook`] backed by `muster-sync`'s [`SyncEngine`] (ticket 16).
//!
//! Built from `config.toml` `[integrations.*]` and the process' secret store
//! ([`muster_sync::default_store`]: the macOS Keychain in release builds). The scheduler calls
//! [`SyncHook::drain`] on every tick (the engine applies the `[sync] debounce_secs` write
//! debounce) and [`SyncHook::run`] on the pull cadence; IPC `sync` / `muster sync` run it with
//! `manual = true` (immediate flush).

use std::sync::Arc;

use jiff::Timestamp;
use muster_core::MusterConfig;
use muster_store::Store;
use muster_sync::secrets::SecretStore;
use muster_sync::{SyncEngine, SyncOptions, SyncReport};
use serde_json::json;

use crate::scheduler::{JobError, Role, SyncHook, SyncOutcome, SyncRequest};

/// [`SyncHook`] running the real sync engine.
#[derive(Debug)]
pub struct EngineSyncHook {
    engine: SyncEngine,
    cadence: Option<muster_sync::engine::Cadence>,
}

impl EngineSyncHook {
    /// Hook around an engine.
    #[must_use]
    pub fn new(engine: SyncEngine) -> Self {
        Self {
            engine,
            cadence: None,
        }
    }

    /// Hook for `config` reading credentials from `secrets`.
    #[must_use]
    pub fn from_config(config: &MusterConfig, secrets: &Arc<dyn SecretStore>) -> Self {
        Self::new(SyncEngine::from_config(&config.config, secrets))
    }
}

/// Production hook: engine from `config` with the default secret store.
#[must_use]
pub fn hook_from_config(config: &MusterConfig) -> Box<dyn SyncHook> {
    Box::new(EngineSyncHook::from_config(
        config,
        &muster_sync::default_store(),
    ))
}

fn outcome(integrations: usize, report: &SyncReport) -> SyncOutcome {
    SyncOutcome {
        integrations,
        message: report.summary(),
        ok: !report.has_errors(),
        report: serde_json::to_value(report).unwrap_or_else(|_| json!({})),
    }
}

impl SyncHook for EngineSyncHook {
    fn integrations(&self) -> usize {
        self.engine.integrations()
    }

    fn set_role(&mut self, role: Role) {
        let cadence = match role {
            Role::Daemon => muster_sync::engine::Cadence::Daemon,
            Role::Tui => muster_sync::engine::Cadence::Tui,
        };
        self.cadence = Some(cadence);
        self.engine.set_cadence(cadence);
    }

    fn pull_interval(&self) -> Option<std::time::Duration> {
        self.cadence.and_then(|c| self.engine.min_pull_interval(c))
    }

    fn run(
        &mut self,
        store: &mut Store,
        req: &SyncRequest,
        now: Timestamp,
    ) -> Result<SyncOutcome, JobError> {
        let opts = SyncOptions {
            provider: req.provider.clone(),
            full: req.full,
            flush: req.manual,
            manual: req.manual,
        };
        if let Some(p) = req.provider.as_deref()
            && !self.engine.matches(p)
        {
            return Err(JobError::UnknownSource {
                needle: format!("integration {p}"),
                suggestion: None,
            });
        }
        let report = self.engine.sync_blocking(store, &opts, now)?;
        Ok(outcome(self.engine.integrations(), &report))
    }

    fn drain(
        &mut self,
        store: &mut Store,
        now: Timestamp,
    ) -> Result<Option<SyncOutcome>, JobError> {
        if !self.engine.has_due_ops(store, now)? {
            return Ok(None);
        }
        let report = self.engine.drain_blocking(store, false, now)?;
        Ok(report
            .changed()
            .then(|| outcome(self.engine.integrations(), &report)))
    }
}
