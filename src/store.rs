use crate::models::{AccountRecord, NotificationSettings, PersistedStore, PromoEvent};
use std::path::PathBuf;
use tokio::sync::RwLock;

pub struct Store {
    path: PathBuf,
    data: RwLock<PersistedStore>,
}

impl Store {
    pub fn load() -> Self {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        let dir = base.join("nocap");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("store.json");

        // Seamless one-time migration from legacy directory if needed
        if !path.exists() {
            let legacy = base.join("token-radar").join("store.json");
            if legacy.exists() {
                if std::fs::copy(&legacy, &path).is_ok() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                    }
                }
            }
        }

        let data = if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(raw) => serde_json::from_str::<PersistedStore>(&raw).unwrap_or_default(),
                Err(_) => PersistedStore::default(),
            }
        } else {
            PersistedStore::default()
        };

        Self {
            path,
            data: RwLock::new(data),
        }
    }

    pub fn store_path(&self) -> &PathBuf {
        &self.path
    }

    async fn persist_locked(path: &PathBuf, data: &PersistedStore) -> Result<(), String> {
        let json = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn snapshot(&self) -> PersistedStore {
        self.data.read().await.clone()
    }

    pub async fn upsert_account(&self, account: AccountRecord) -> Result<AccountRecord, String> {
        let mut guard = self.data.write().await;
        if let Some(existing) = guard.accounts.iter_mut().find(|a| a.id == account.id) {
            *existing = account.clone();
        } else {
            guard.accounts.push(account.clone());
        }
        Self::persist_locked(&self.path, &guard).await?;
        Ok(account)
    }

    pub async fn update_account<F>(&self, id: &str, f: F) -> Result<Option<AccountRecord>, String>
    where
        F: FnOnce(&mut AccountRecord),
    {
        let mut guard = self.data.write().await;
        let updated = if let Some(acc) = guard.accounts.iter_mut().find(|a| a.id == id) {
            f(acc);
            Some(acc.clone())
        } else {
            None
        };
        if updated.is_some() {
            Self::persist_locked(&self.path, &guard).await?;
        }
        Ok(updated)
    }

    pub async fn delete_account(&self, id: &str) -> Result<bool, String> {
        let mut guard = self.data.write().await;
        let before = guard.accounts.len();
        guard.accounts.retain(|a| a.id != id);
        let removed = guard.accounts.len() < before;
        if removed {
            Self::persist_locked(&self.path, &guard).await?;
        }
        Ok(removed)
    }

    pub async fn add_promo_event(&self, event: PromoEvent) -> Result<PromoEvent, String> {
        let mut guard = self.data.write().await;
        guard.promo_events.push(event.clone());
        Self::persist_locked(&self.path, &guard).await?;
        Ok(event)
    }

    pub async fn delete_promo_event(&self, id: &str) -> Result<bool, String> {
        let mut guard = self.data.write().await;
        let before = guard.promo_events.len();
        guard.promo_events.retain(|e| e.id != id);
        let removed = guard.promo_events.len() < before;
        if removed {
            Self::persist_locked(&self.path, &guard).await?;
        }
        Ok(removed)
    }

    pub async fn update_notifications(
        &self,
        settings: NotificationSettings,
    ) -> Result<NotificationSettings, String> {
        let mut guard = self.data.write().await;
        guard.notifications = settings.clone();
        Self::persist_locked(&self.path, &guard).await?;
        Ok(settings)
    }

    pub async fn set_menu_bar_mode(&self, mode: String) -> Result<String, String> {
        let normalized = match mode.as_str() {
            "overall" | "providers" | "cook_first" | "urgent_reset" => mode,
            _ => "overall".into(),
        };
        let mut guard = self.data.write().await;
        guard.menu_bar_mode = normalized.clone();
        Self::persist_locked(&self.path, &guard).await?;
        Ok(normalized)
    }
}
