//! Small write-ahead ledger for user messages. A process dying at any point after
//! reservation leaves a non-replayable entry. The transcript has a separate retention
//! policy and is never used to decide whether an identical message may run again.
use super::{HarnessManager, Receipt, Result, TurnDispatchReceipt, write_private_file};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, fs::{self, File, OpenOptions}, io, os::unix::fs::OpenOptionsExt, path::PathBuf};

const LIMIT: usize = 2048;
// Includes JSON framing, both 64-character digests, and opaque thread/turn ids.
const MAX_BYTES: u64 = (LIMIT as u64) * 1024;
const UNAVAILABLE: &str = "receipt_store_unavailable";
const UNCERTAIN: &str = "command_unconfirmed";

#[derive(Clone, Serialize, Deserialize)]
enum Outcome {
    Pending,
    Accepted(String),
    Steered,
    Created,
    Rejected(String),
    Unconfirmed,
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    key: String,
    fingerprint: String,
    thread: Option<String>,
    outcome: Outcome,
}

impl Entry {
    fn replay(self, manager: &HarnessManager) -> Result<Receipt> {
        let current = || {
            let expected = self.thread.as_deref().ok_or(UNCERTAIN)?;
            manager.threads().values()
                .filter(|r| r.ready && manager.visible(r))
                .map(|r| &r.state.snapshot.thread)
                .find(|t| digest(t.thread_id.as_bytes()) == expected)
                .cloned().ok_or_else(|| "thread_not_found".to_owned())
        };
        match self.outcome {
            Outcome::Accepted(turn_id) => Ok(Receipt::Turn(TurnDispatchReceipt {
                thread_id: current()?.thread_id, turn_id,
            })),
            Outcome::Steered => Ok(Receipt::Done),
            Outcome::Created => Ok(Receipt::Created(Box::new(current()?))),
            Outcome::Rejected(code) if rejected(&code) => Err(code),
            _ => Err(UNCERTAIN.into()),
        }
    }

    fn status(&self) -> Value {
        match &self.outcome {
            Outcome::Accepted(id) => json!({"status": "accepted", "turn_id": id}),
            Outcome::Created | Outcome::Steered => json!({"status": "accepted"}),
            Outcome::Rejected(_) => json!({"status": "rejected"}),
            Outcome::Pending | Outcome::Unconfirmed => json!({"status": "unconfirmed"}),
        }
    }
}

// Never save provider diagnostics: they may contain prompts, paths or credentials.
// Only explicit preflight refusals can be classified as definitely not sent.
fn rejected(code: &str) -> bool {
    matches!(code, "turn_active" | "turn_mismatch" | "thread_initializing" | "permission_denied"
        | "approval_scope_required" | "attachment_not_allowed" | "attachment_not_found"
        | "attachments_unsupported" | "too_many_attachments" | "settings_provider_mismatch")
}

fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

// Thread commands share an id across devices. Keep their namespace separate from per-device turn ids.
pub(super) fn thread_command_key(command: &str) -> String {
    digest(json!(["thread-command", null, command]).to_string().as_bytes())
}

#[derive(Clone)]
pub(super) struct Reservation {
    path: PathBuf,
    entry: Entry,
}

impl HarnessManager {
    pub(super) fn command_key(&self, command: &str) -> String {
        let actor = self.is_remote().then_some(self.device.as_deref().unwrap_or(""));
        digest(json!([actor, command]).to_string().as_bytes())
    }

    pub(super) fn reservation(&self, key: &str, thread: Option<&str>, args: &str) -> Option<Reservation> {
        let path = self.inner.persistence.get()?.path.with_extension("receipts.json");
        let mut hash = Sha256::new();
        hash.update(key.as_bytes());
        hash.update(thread.unwrap_or("").as_bytes());
        hash.update([0]);
        hash.update(args.as_bytes());
        Some(Reservation {
            path,
            entry: Entry {
                key: key.into(), fingerprint: format!("{:x}", hash.finalize()),
                thread: thread.map(|id| digest(id.as_bytes())), outcome: Outcome::Pending,
            },
        })
    }

    // Harness-only test crates do not include the HTTP layer.
    #[allow(dead_code)]
    pub(crate) async fn message_receipt(&self, thread: &str, command: &str) -> Result<Value> {
        self.ensure_visible(thread)?;
        let key = self.command_key(command);
        let unknown = json!({"status": "unknown"});
        let Some(ticket) = self.reservation(&key, Some(thread), "") else { return Ok(unknown) };
        let entry = ticket.access(|entries, expected| {
            let result = entries.iter().find(|e| e.key == expected.key && e.thread == expected.thread).cloned();
            Ok((result, false))
        }).await?;
        self.ensure_visible(thread)?;
        Ok(entry.map_or(unknown, |e| e.status()))
    }

    pub(super) async fn recorded(
        &self, reservation: Option<Reservation>, job: impl Future<Output = Result<Receipt>>,
    ) -> Result<Receipt> {
        let Some(ticket) = reservation else { return job.await };
        if let Some(prior) = ticket.claim().await? { return prior.replay(self); }
        let result = job.await;
        if ticket.complete(&result).await.is_err() {
            // The durable Pending entry still protects a retry. Do not obscure the
            // actual outcome of a dispatch that this caller witnessed.
            tracing::warn!("Unable to finalize message receipt");
        }
        result
    }
}

impl Reservation {
    // A separate lock inode survives the atomic replacement of the data file. This
    // covers an old server draining and its replacement accepting a reconnect.
    async fn access<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut VecDeque<Entry>, Entry) -> Result<(T, bool)> + Send + 'static,
    {
        let Self { path, entry } = self.clone();
        tokio::task::spawn_blocking(move || {
            let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
            fs::create_dir_all(dir).map_err(|_| UNAVAILABLE)?;
            let guard = OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600)
                .open(path.with_extension("lock")).map_err(|_| UNAVAILABLE)?;
            guard.lock().map_err(|_| UNAVAILABLE)?;
            let mut entries: VecDeque<Entry> = match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() && meta.len() <= MAX_BYTES => {
                    let data = fs::read(&path).map_err(|_| UNAVAILABLE)?;
                    serde_json::from_slice(&data).map_err(|_| UNAVAILABLE)?
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => VecDeque::new(),
                _ => return Err(UNAVAILABLE.into()),
            };
            if entries.len() > LIMIT { return Err(UNAVAILABLE.into()); }
            let (out, changed) = f(&mut entries, entry)?;
            if changed {
                let bytes = serde_json::to_vec(&entries).map_err(|_| UNAVAILABLE)?;
                if bytes.len() as u64 > MAX_BYTES { return Err(UNAVAILABLE.into()); }
                write_private_file(&path, &bytes).map_err(|_| UNAVAILABLE)?;
                File::open(dir).and_then(|file| file.sync_all()).map_err(|_| UNAVAILABLE)?;
            }
            Ok(out)
        }).await.map_err(|_| UNAVAILABLE)?
    }

    async fn claim(&self) -> Result<Option<Entry>> {
        self.access(|entries, expected| {
            if let Some(prior) = entries.iter().find(|e| e.key == expected.key) {
                if prior.fingerprint != expected.fingerprint { return Err("command_id_conflict".into()); }
                return Ok((Some(prior.clone()), false));
            }
            if entries.len() == LIMIT {
                let index = entries.iter().position(|e| !matches!(e.outcome, Outcome::Pending))
                    .ok_or("command_queue_full")?;
                entries.remove(index);
            }
            entries.push_back(expected);
            Ok((None, true))
        }).await
    }

    async fn complete(&self, result: &Result<Receipt>) -> Result<()> {
        let mut created = None;
        let outcome = match result {
            Ok(Receipt::Turn(turn)) if super::valid_resume_id(&turn.turn_id) => Outcome::Accepted(turn.turn_id.clone()),
            Ok(Receipt::Done) => Outcome::Steered,
            Ok(Receipt::Created(t)) => {
                created = Some(digest(t.thread_id.as_bytes()));
                Outcome::Created
            }
            // Use existing ledger outcomes for compatibility with earlier builds. Never persist response text.
            Ok(Receipt::Command(response)) if response.ok => {
                if let Some(child) = &response.thread {
                    created = Some(digest(child.thread_id.as_bytes()));
                    Outcome::Created
                } else {
                    Outcome::Steered
                }
            }
            Err(code) if rejected(code) => Outcome::Rejected(code.clone()),
            _ => Outcome::Unconfirmed,
        };
        self.access(move |entries, expected| {
            let entry = entries.iter_mut().find(|e| e.key == expected.key && e.fingerprint == expected.fingerprint)
                .ok_or(UNAVAILABLE)?;
            if created.is_some() { entry.thread = created; }
            entry.outcome = outcome;
            Ok(((), true))
        }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::uid;
    use chat_protocol::{Provider, ProviderSettings};
    use std::os::unix::fs::PermissionsExt;

    fn fixture() -> (HarnessManager, PathBuf) {
        let path = std::env::temp_dir().join(format!("nocap-receipt-{}", uid())).join("threads.json");
        let m = HarnessManager::with_binaries("-", "-", "-").with_persistence(&path);
        let t = HarnessManager::new_summary("chat".into(), None, Provider::Claude, "chat".into(), None,
            ProviderSettings::default_for(Provider::Claude), None, true);
        m.insert(t, uid()).unwrap();
        m.threads_mut().get_mut("chat").unwrap().ready = true;
        (m, path)
    }

    #[tokio::test]
    async fn fork_replay_after_restart_returns_the_same_visible_child_across_devices() {
        let (m, path) = fixture();
        let child = HarnessManager::new_summary("child-id".into(), None, Provider::Claude, "child-title".into(),
            None, ProviderSettings::default_for(Provider::Claude), None, true);
        m.insert(child.clone(), uid()).unwrap();
        m.threads_mut().get_mut("child-id").unwrap().ready = true;
        m.flush_persistence().await.unwrap();
        m.dispatch("chat", "private-fork-id", json!(["command","fork",null]), async move {
            Ok(Receipt::Command(Box::new(super::super::ThreadCommandResponse {
                ok: true, kind: "forked".into(), thread: Some(child), text: None,
            })))
        }).await.unwrap();
        let restarted = HarnessManager::with_binaries("-", "-", "-").with_persistence(&path);
        let phone = restarted.with_remote_device(true, true, "other-device");
        let reply = phone.run_thread_command_once("chat", "/fork", None, "private-fork-id").await.unwrap();
        assert_eq!(reply.thread.unwrap().thread_id, "child-id");
        assert_eq!(reply.kind, "forked");
        assert_eq!(phone.run_thread_command_once("chat", "side", None, "private-fork-id").await.unwrap_err(), "command_id_conflict");
        restarted.set_remote_shared("child-id", false).unwrap();
        assert_eq!(phone.run_thread_command_once("chat", "fork", None, "private-fork-id").await.unwrap_err(), "thread_not_found");
        let data = fs::read_to_string(path.with_extension("receipts.json")).unwrap();
        for sensitive in ["child-id", "child-title", "private-fork-id"] { assert!(!data.contains(sensitive)); }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn restart_replays_only_the_exact_send_and_steer_for_the_original_device() {
        let (m, path) = fixture();
        m.flush_persistence().await.unwrap();
        let phone = m.with_remote_device(true, true, "device-private");
        let payload = json!(["send", "private prompt", null, []]);
        let hit = phone.dispatch("chat", "private-command", payload.clone(), async {
            Ok(Receipt::Turn(TurnDispatchReceipt { thread_id: "chat".into(), turn_id: "abc".into() }))
        }).await.unwrap();
        assert!(matches!(hit, Receipt::Turn(_)));
        m.dispatch("chat", "direct", json!(["steer", "abc", "follow up"]), async { Ok(Receipt::Done) }).await.unwrap();
        let restarted = HarnessManager::with_binaries("-", "-", "-").with_persistence(&path);
        let phone = restarted.with_remote_device(true, true, "device-private");
        assert_eq!(phone.send_turn("chat", "private prompt", None, "private-command").await.unwrap().turn_id, "abc");
        assert_eq!(phone.send_turn("chat", "different", None, "private-command").await.unwrap_err(), "command_id_conflict");
        assert_eq!(phone.message_receipt("chat", "private-command").await.unwrap(), json!({"status":"accepted","turn_id":"abc"}));
        assert_eq!(restarted.message_receipt("chat", "private-command").await.unwrap()["status"], "unknown");
        let other = restarted.with_remote_device(true, true, "another-device");
        assert_eq!(other.message_receipt("chat", "private-command").await.unwrap()["status"], "unknown");
        restarted.steer_turn("chat", "abc", "follow up", "direct").await.unwrap();
        assert_eq!(restarted.message_receipt("chat", "direct").await.unwrap()["status"], "accepted");
        restarted.set_remote_shared("chat", false).unwrap();
        assert_eq!(phone.message_receipt("chat", "private-command").await.unwrap_err(), "thread_not_found");
        let file = path.with_extension("receipts.json");
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        let data = fs::read_to_string(file).unwrap();
        for sensitive in ["private-command", "private prompt", "device-private", "follow up", "chat"] {
            assert!(!data.contains(sensitive));
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn interrupted_reservation_corruption_and_conflict_never_launch_a_job() {
        let (m, path) = fixture();
        let ticket = m.reservation(&m.command_key("cmd"), Some("chat"), "payload").unwrap();
        let (a,b) = tokio::join!(ticket.claim(), ticket.claim());
        assert_ne!(a.unwrap().is_some(), b.unwrap().is_some());
        assert_eq!(m.message_receipt("chat", "cmd").await.unwrap()["status"], "unconfirmed");
        let abort = || async { panic!("unexpected dispatch") };
        assert_eq!(m.recorded(Some(ticket.clone()), abort()).await.err().unwrap(), UNCERTAIN);
        let changed = m.reservation(&m.command_key("cmd"), Some("other"), "payload");
        assert_eq!(m.recorded(changed, abort()).await.err().unwrap(), "command_id_conflict");
        fs::write(&ticket.path, b"{").unwrap();
        assert_eq!(m.recorded(Some(ticket), abort()).await.err().unwrap(), UNAVAILABLE);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn transport_diagnostics_are_neither_persisted_nor_assumed_to_be_a_rejection() {
        let (m, path) = fixture();
        for (cmd, error, status) in [("1", "transport closed: secret", "unconfirmed"), ("2", "turn_active", "rejected")] {
            let ticket = m.reservation(&m.command_key(cmd), Some("chat"), "payload");
            assert_eq!(m.recorded(ticket, async { Err(error.into()) }).await.err().unwrap(), error);
            assert_eq!(m.message_receipt("chat", cmd).await.unwrap()["status"], status);
        }
        assert!(!fs::read_to_string(path.with_extension("receipts.json")).unwrap().contains("secret"));
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
    #[tokio::test]
    async fn bounded_history_evicts_a_completed_command_before_an_unresolved_claim() {
        let (m, path) = fixture();
        let ticket = m.reservation(&m.command_key("new"), Some("chat"), "payload").unwrap();
        ticket.access(|entries, expected| {
            for i in 0..LIMIT {
                entries.push_back(Entry {
                    key: i.to_string(),
                    outcome: if i == 0 { Outcome::Pending } else { Outcome::Steered },
                    ..expected.clone()
                });
            }
            Ok(((), true))
        }).await.unwrap();
        assert!(ticket.claim().await.unwrap().is_none());
        ticket.access(|entries, _| {
            assert_eq!(entries.len(), LIMIT);
            assert_eq!(entries.front().unwrap().key, "0");
            assert!(!entries.iter().any(|e| e.key == "1"));
            Ok(((), false))
        }).await.unwrap();
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

}
