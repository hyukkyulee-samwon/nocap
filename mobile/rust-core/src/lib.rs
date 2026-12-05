pub mod client;
mod jni_bridge;
pub mod reconnect;
pub mod state;

pub use client::{
    MobileCoreEngine, NormalizedEndpoints, fetch_session_transcript, pair_device,
    validate_endpoint_url,
};
pub use state::{
    ConnectionStatus, MobileStateStore, MobileUiState, RecentWorkspace, RemoteBootstrap,
    RemoteRecentSession,
};

pub fn mobile_core_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chat_protocol::{
        HarnessEvent, HarnessThreadSummary, OrderedThreadState, PROTOCOL_VERSION, SubscribeTarget,
        ThreadSnapshot, WsServerMsg,
    };
    use proptest::prelude::*;
    use rand::{SeedableRng, rngs::StdRng, seq::SliceRandom};
    use serde_json::{Value, json};

    use crate::reconnect::{BackoffPolicy, DisconnectReason::*, should_retry};

    pub(crate) fn summary(id: &str, status: &str, time: &str) -> HarnessThreadSummary {
        serde_json::from_value(json!({
            "thread_id": id, "provider": "codex", "title": id, "status": status,
            "settings": { "provider": "codex" }, "epoch": "a", "last_seq": 0,
            "updated_at": time, "pending_approval_count": if status == "needs_approval" { 2 } else { 0 }
        })).unwrap()
    }

    pub(crate) fn snapshot(id: &str) -> ThreadSnapshot {
        serde_json::from_value(json!({
            "thread": summary(id, "idle", "2026-12-05T00:00:00Z"),
            "items": [], "pending_approvals": [], "epoch": "a", "seq": 0,
        }))
        .unwrap()
    }

    fn event(seq: u64, text: &str) -> HarnessEvent {
        serde_json::from_value(json!({
            "v": PROTOCOL_VERSION, "thread_id": "t", "epoch": "a", "seq": seq,
            "provider": "codex", "timestamp": "2026-12-05T01:00:00Z",
            "payload": {"kind":"text_delta", "item_id": "msg", "delta": text }
        }))
        .unwrap()
    }

    pub(crate) fn hello(threads: Vec<HarnessThreadSummary>) -> WsServerMsg {
        WsServerMsg::Hello {
            v: PROTOCOL_VERSION,
            epoch: "a".into(),
            capabilities: vec![],
            cook_order: vec![],
            threads,
        }
    }

    fn view(store: &MobileStateStore) -> Value {
        serde_json::from_str(&store.drain_snapshot_json()).unwrap()
    }

    fn selected() -> MobileStateStore {
        let store = MobileStateStore::default();
        store.apply_server_msg(WsServerMsg::Snapshot {
            snapshot: snapshot("t"),
        });
        store.select_thread(Some("t".into()));
        store
    }

    fn cursor(seq: u64) -> SubscribeTarget {
        SubscribeTarget {
            thread_id: "t".into(),
            epoch: Some("a".into()),
            after_seq: seq,
        }
    }

    #[test]
    fn backoff_is_seeded_capped_and_resettable() {
        let mut one = BackoffPolicy::seeded(3);
        let mut two = BackoffPolicy::seeded(3);
        let mut capped_delays = std::collections::HashSet::new();
        for i in 0..256 {
            let ms = one.next_delay_ms();
            assert_eq!(ms, two.next_delay_ms());
            assert!(ms <= (1000_u64 << i.min(5)).min(30_000));
            assert_eq!(one.attempt(), i + 1);
            if i >= 5 {
                capped_delays.insert(ms);
            }
        }
        assert!(capped_delays.len() > 1);
        one.reset();
        assert_eq!(one.attempt(), 0);
        assert!(one.next_delay_ms() <= 1000);
        assert_eq!(one.attempt(), 1);
        assert!(should_retry(ServerClose) && should_retry(TransientNetwork));
        for reason in [
            AuthRevoked,
            ManualDisconnect,
            TlsError,
            UpdateRequired,
            EndpointGone,
        ] {
            assert!(!should_retry(reason));
        }
    }

    #[test]
    fn endpoint_normalization_and_cleartext_boundaries() {
        for host in [
            "127.0.0.1",
            "localhost",
            "[::1]",
            "10.0.2.2",
            "100.64.0.0",
            "100.127.255.255",
        ] {
            let url = format!("http://{host}:7474");
            let normalized = validate_endpoint_url(&url).unwrap();
            assert_eq!(normalized.http_base, url);
            assert_eq!(normalized.ws_url, format!("ws://{host}:7474/ws/chat"));
        }
        assert_eq!(
            validate_endpoint_url("https://example.com/service/").unwrap(),
            NormalizedEndpoints {
                http_base: "https://example.com/service".into(),
                ws_url: "wss://example.com/service/ws/chat".into()
            }
        );
        for host in [
            "example.com",
            "localhost.example.com",
            "[::2]",
            "10.0.2.3",
            "192.168.1.1",
            "100.63.255.255",
            "100.128.0.0",
        ] {
            assert!(
                validate_endpoint_url(&format!("http://{host}")).is_err(),
                "{host}"
            );
        }
        for url in [
            "ws://localhost",
            "ftp://example.com",
            "garbage",
            "https://private-marker@example.com",
            "https://example.com/?private-marker",
            "https://example.com/#private-marker",
        ] {
            assert!(
                !validate_endpoint_url(url)
                    .unwrap_err()
                    .contains("private-marker")
            );
        }
    }

    #[test]
    fn thread_priority_recency_ties_and_approvals() {
        let a = "2026-12-01T01:00:00Z";
        let b = "2026-12-01T01:00:00.250Z";
        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![
            summary("old", "idle", a),
            summary("r", "running", a),
            summary("z", "error", b),
            summary("s", "stopping", b),
            summary("a", "idle", b),
            summary("p", "needs_approval", a),
        ]));
        let ui = view(&store);
        let ids: Vec<_> = ui["threads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["thread_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["p", "s", "r", "a", "z", "old"]);
        assert_eq!(ui["pending_approvals_total"], 2);
    }

    #[test]
    fn unicode_replay_resumes_from_last_contiguous_event_and_survives_disconnect() {
        let store = selected();
        for (seq, text) in [(1, "안녕"), (3, "세요 🚀"), (3, "세요 🚀")] {
            store.apply_server_msg(WsServerMsg::Event {
                event: event(seq, text),
            });
        }
        assert_eq!(store.subscriptions_for_reconnect(), vec![cursor(1)]);
        let mut head = summary("t", "running", "2026-12-05T01:00:00Z");
        head.last_seq = 8;
        store.apply_server_msg(hello(vec![head]));
        assert_eq!(store.select_thread(Some("t".into())), Some(cursor(1)));
        store.apply_server_msg(WsServerMsg::Event {
            event: event(2, "하"),
        });
        let before = view(&store);
        assert_eq!(
            before["active_snapshot"]["items"][0]["text"],
            "안녕하세요 🚀"
        );
        assert_eq!(store.subscriptions_for_reconnect(), vec![cursor(3)]);
        let version = store.version();
        store.apply_server_msg(WsServerMsg::Event {
            event: event(2, "하"),
        });
        assert_eq!(store.version(), version);
        store.set_connection(ConnectionStatus::Disconnected);
        let offline = view(&store);
        assert_eq!(offline["active_snapshot"], before["active_snapshot"]);
        assert_eq!(offline["connection"]["status"], "disconnected");
        assert!(store.version() > version);
    }

    #[test]
    fn history_expiry_and_epoch_mismatch_request_one_fresh_snapshot() {
        for epoch_mismatch in [false, true] {
            let store = selected();
            store.apply_server_msg(WsServerMsg::Event {
                event: event(1, "old"),
            });
            let message = if epoch_mismatch {
                let mut next = event(1, "new");
                next.epoch = "b".into();
                WsServerMsg::Event { event: next }
            } else {
                WsServerMsg::HistoryExpired {
                    thread_id: "t".into(),
                    epoch: "a".into(),
                    earliest_seq: 10,
                }
            };
            let cold = SubscribeTarget {
                thread_id: "t".into(),
                epoch: None,
                after_seq: 0,
            };
            let version = store.version();
            assert_eq!(store.apply_server_msg(message.clone()), vec![cold.clone()]);
            assert!(store.version() > version);
            assert!(store.apply_server_msg(message).is_empty());
            assert_eq!(store.subscriptions_for_reconnect(), vec![cold]);
            let mut fresh = snapshot("t");
            fresh.seq = 15;
            fresh.thread.last_seq = 15;
            store.apply_server_msg(WsServerMsg::Snapshot { snapshot: fresh });
            assert_eq!(store.subscriptions_for_reconnect(), vec![cursor(15)]);
            assert_eq!(view(&store)["active_snapshot"]["items"], json!([]));
        }
    }

    #[test]
    fn snapshots_and_cursors_are_isolated_by_thread_and_endpoint() {
        let store = selected();
        store.begin_connection("https://a.example".into());
        store.apply_server_msg(WsServerMsg::Event {
            event: event(1, "first"),
        });
        store.apply_server_msg(WsServerMsg::Snapshot {
            snapshot: snapshot("other"),
        });
        let other = store.select_thread(Some("other".into())).unwrap();
        assert_eq!(other.after_seq, 0);
        assert_eq!(
            view(&store)["active_snapshot"]["thread"]["thread_id"],
            "other"
        );
        assert_eq!(store.select_thread(Some("t".into())), Some(cursor(1)));
        store.select_thread(None);
        assert!(store.subscriptions_for_reconnect().is_empty());
        let old_version = store.version();
        store.begin_connection("https://b.example".into());
        assert!(store.version() > old_version);
        assert!(view(&store)["threads"].as_array().unwrap().is_empty());
        assert_eq!(store.select_thread(Some("t".into())).unwrap().epoch, None);
    }

    #[test]
    fn recency_uses_instants_across_years_offsets_and_fractional_precision() {
        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![
            summary("earliest", "idle", "2027-01-01T07:00:00+09:00"),
            summary("tie-b", "idle", "2026-12-31T15:00:00.01000-08:00"),
            summary("tie-a", "idle", "2026-12-31T23:00:00.01Z"),
            summary("latest", "idle", "2027-01-01T00:00:00.0101+01:00"),
        ]));
        let ui = view(&store);
        let ids: Vec<_> = ui["threads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["thread_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["latest", "tie-a", "tie-b", "earliest"]);
    }

    #[test]
    fn snapshot_correction_preserves_buffered_events_and_command_errors_reach_ui() {
        let store = selected();
        store.apply_server_msg(WsServerMsg::Event {
            event: event(1, "old"),
        });
        store.apply_server_msg(WsServerMsg::Event {
            event: event(3, "c"),
        });
        let mut corrected: ThreadSnapshot =
            serde_json::from_value(view(&store)["active_snapshot"].clone()).unwrap();
        corrected.items[0].text = "a".into();
        store.apply_server_msg(WsServerMsg::Snapshot {
            snapshot: corrected,
        });
        store.apply_server_msg(WsServerMsg::Event {
            event: event(2, "b"),
        });
        store.apply_server_msg(WsServerMsg::CommandAck {
            command_id: "cmd".into(),
            ok: false,
            error: Some("Denied".into()),
            thread_id: Some("t".into()),
            turn_id: None,
        });
        let ui = view(&store);
        assert_eq!(ui["active_snapshot"]["items"][0]["text"], "abc");
        assert_eq!(ui["last_error"], "Denied");
        assert_eq!(ui["last_command_ack"]["command_id"], "cmd");
        assert_eq!(ui["last_command_ack"]["ok"], false);
        assert_eq!(ui["last_command_ack"]["thread_id"], "t");
    }

    proptest! {
        #[test]
        fn shuffled_duplicate_deltas_match_the_shared_ordered_fold(
            chunks in prop::collection::vec("[가-힣a-z🚀 ]{1,6}", 1..40),
            seed in any::<u64>(),
        ) {
            let store = selected();
            let mut canonical = OrderedThreadState::from_snapshot(snapshot("t"));
            let mut wire = Vec::new();
            for (index, text) in chunks.iter().enumerate() {
                let e = event(index as u64 + 1, text);
                canonical.apply_event(e.clone());
                wire.extend([e.clone(), e]);
            }
            wire.shuffle(&mut StdRng::seed_from_u64(seed));
            for event in wire {
                let resync = store.apply_server_msg(WsServerMsg::Event { event });
                prop_assert!(resync.is_empty());
            }
            prop_assert_eq!(store.subscriptions_for_reconnect(), vec![cursor(chunks.len() as u64)]);
            prop_assert_eq!(&view(&store)["active_snapshot"], &json!(canonical.snapshot));
        }
    }
}
