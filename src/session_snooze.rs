//! User-requested session reminders. Only thread IDs and deadlines are persisted.
//! Thread epochs rotate on restart, so they guard edits, not the stored reminder.
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};
use chrono::Utc;
use uuid::Uuid;

#[derive(Default)]
struct State {
    path: Option<PathBuf>,
    deadlines: BTreeMap<String, i64>,
}

#[derive(Default)]
pub struct SessionSnoozes(Mutex<State>);

impl State {
    fn commit(&mut self, next: BTreeMap<String, i64>) -> Result<(), String> {
        if let Some(path) = &self.path {
            let tmp = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
            let data = serde_json::to_vec(&next).map_err(|_| "snooze_storage")?;
            if fs::write(&tmp, data).and_then(|()| fs::rename(&tmp, path)).is_err() {
                let _ = fs::remove_file(tmp);
                return Err("snooze_storage".into());
            }
        }
        self.deadlines = next;
        Ok(())
    }
}

impl SessionSnoozes {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn restore(&self, path: PathBuf) {
        let deadlines = fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        *self.state() = State { path: Some(path), deadlines };
    }

    pub fn until(&self, id: &str) -> i64 {
        self.state().deadlines.get(id).copied().unwrap_or_default()
    }

    pub fn muted(&self, id: &str) -> bool {
        self.until(id) > Utc::now().timestamp_millis()
    }

    pub fn update(&self, id: &str, minutes: u16, expected: i64) -> Result<i64, String> {
        if !matches!(minutes, 0 | 15 | 60 | 240) { return Err("invalid_snooze".into()); }
        let mut state = self.state();
        if state.deadlines.get(id).copied().unwrap_or_default() != expected {
            return Err("snooze_changed".into());
        }
        let mut next = state.deadlines.clone();
        let until = if minutes == 0 {
            next.remove(id);
            0
        } else {
            let deadline = Utc::now().timestamp_millis() + i64::from(minutes) * 60_000;
            next.insert(id.to_owned(), deadline);
            deadline
        };
        state.commit(next)?;
        Ok(until)
    }

    /// Persist removal before dispatch, so a restart cannot duplicate the reminder.
    pub fn claim_due(&self, now: i64) -> Vec<String> {
        let mut state = self.state();
        let due: Vec<_> = state.deadlines.iter().filter(|(_, t)| **t <= now).map(|(id, _)| id.clone()).collect();
        if due.is_empty() { return due; }
        let mut next = state.deadlines.clone();
        for id in &due { next.remove(id); }
        if state.commit(next).is_err() { return Vec::new(); }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snooze_survives_restart_and_fires_once() {
        let path = std::env::temp_dir().join(format!("snooze-{}.json", Uuid::new_v4()));
        let a = SessionSnoozes::default();
        a.restore(path.clone());
        let until = a.update("thread", 15, 0).unwrap();
        assert!(a.muted("thread"));
        assert!(a.update("thread", 60, 0).is_err());
        let b = SessionSnoozes::default();
        b.restore(path.clone());
        assert_eq!(b.until("thread"), until);
        assert!(b.claim_due(until - 1).is_empty());
        assert_eq!(b.claim_due(until), ["thread"]);
        a.restore(path.clone());
        assert!(a.claim_due(until).is_empty());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn snooze_cancel_and_failed_save_never_mute() {
        let a = SessionSnoozes::default();
        assert!(a.update("a", 1, 0).is_err());
        let until = a.update("a", 240, 0).unwrap();
        assert_eq!(a.update("a", 0, until), Ok(0));
        assert!(!a.muted("a"));
        assert!(a.claim_due(i64::MAX).is_empty());
        a.restore(std::env::temp_dir().join(Uuid::new_v4().to_string()).join("snooze.json"));
        assert!(a.update("a", 60, 0).is_err());
        assert!(!a.muted("a"));
    }
}
