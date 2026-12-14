use crate::storage::Storage;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use tracing::error;

#[derive(Clone)]
pub struct KillSwitch {
    active: Arc<AtomicBool>,
    reason: Arc<RwLock<Option<String>>>,
    file_path: PathBuf,
    enabled: bool,
}

impl KillSwitch {
    pub fn new(enabled: bool, file_path: PathBuf) -> Self {
        Self {
            active: Arc::new(AtomicBool::new(false)),
            reason: Arc::new(RwLock::new(None)),
            file_path,
            enabled,
        }
    }

    pub async fn sync_from_storage_and_file(&self, storage: &Storage) -> anyhow::Result<bool> {
        if !self.enabled {
            return Ok(false);
        }
        let (db_active, db_reason) = storage.is_kill_switch_active().await?;
        let file_active = self.file_path.exists();

        if db_active || file_active {
            let reason = db_reason.unwrap_or_else(|| {
                if file_active {
                    format!("kill switch sentinel file detected at {}", self.file_path.display())
                } else {
                    "persisted kill switch active".to_string()
                }
            });
            self.active.store(true, Ordering::SeqCst);
            *self.reason.write().unwrap() = Some(reason);
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn trigger(&self, storage: &Storage, reason: &str) -> anyhow::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        self.active.store(true, Ordering::SeqCst);
        *self.reason.write().unwrap() = Some(reason.to_string());
        storage.set_kill_switch(true, Some(reason)).await?;
        storage
            .record_risk_event("KILL_SWITCH_TRIGGERED", "CRITICAL", None, reason, None)
            .await?;
        error!(reason = %reason, "[CRITICAL] EMERGENCY KILL SWITCH ACTIVATED");
        Ok(())
    }

    pub fn is_triggered(&self) -> bool {
        if !self.enabled {
            return false;
        }
        if self.file_path.exists() {
            self.active.store(true, Ordering::SeqCst);
            let mut guard = self.reason.write().unwrap();
            if guard.is_none() {
                *guard = Some(format!(
                    "kill switch sentinel file present: {}",
                    Path::new(&self.file_path).display()
                ));
            }
            return true;
        }
        self.active.load(Ordering::SeqCst)
    }

    pub fn reason(&self) -> Option<String> {
        self.reason.read().unwrap().clone()
    }
}
