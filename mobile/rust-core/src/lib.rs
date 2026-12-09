pub mod client;
mod jni_bridge;
pub mod reconnect;
pub mod state;

pub use client::{
    MobileCoreEngine, NormalizedEndpoints, activate_remote_account, fetch_remote_quotas,
    fetch_session_transcript, pair_device, refresh_remote_quotas, start_remote_5h,
    toggle_remote_notifications, validate_endpoint_url,
};
pub use state::{
    ConnectionStatus, MobileStateStore, MobileUiState, RecentWorkspace, RemoteBootstrap,
    RemoteRecentSession,
};

pub fn mobile_core_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

mod pairing_proof {
    // FIPS 180-4, sections 5.1.1 and 6.2.2. Pairing inputs are small enough to pad in memory.
    fn sha256(input: &[u8]) -> [u8; 32] {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut hash = [
            0x6a09e667u32,
            0xbb67ae85,
            0x3c6ef372,
            0xa54ff53a,
            0x510e527f,
            0x9b05688c,
            0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut padded = input.to_vec();
        padded.push(0x80);
        padded.resize((padded.len() + 8).next_multiple_of(64) - 8, 0);
        padded.extend_from_slice(&(input.len() as u64 * 8).to_be_bytes());
        for block in padded.as_chunks::<64>().0 {
            let mut w = [0u32; 64];
            for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
                *word = u32::from_be_bytes(*bytes);
            }
            for i in 16..64 {
                let x = w[i - 15];
                let y = w[i - 2];
                let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
                let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = hash;
            for (k, word) in K.into_iter().zip(w) {
                let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let choose = (e & f) ^ (!e & g);
                let t1 = h
                    .wrapping_add(sum1)
                    .wrapping_add(choose)
                    .wrapping_add(k)
                    .wrapping_add(word);
                let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let majority = (a & b) ^ (a & c) ^ (b & c);
                let t2 = sum0.wrapping_add(majority);
                [a, b, c, d, e, f, g, h] =
                    [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
            }
            for (word, delta) in hash.iter_mut().zip([a, b, c, d, e, f, g, h]) {
                *word = word.wrapping_add(delta);
            }
        }
        let mut digest = [0; 32];
        for (bytes, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(hash) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    fn hex_lower(bytes: &[u8]) -> String {
        use std::fmt::Write;
        let mut hex = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            write!(hex, "{byte:02x}").unwrap();
        }
        hex
    }

    pub(super) fn pairing_replace_proof<'a>(
        code: &str,
        bearer: Option<&'a str>,
    ) -> Option<(&'a str, String)> {
        let bearer = bearer?.trim();
        let (id, secret) = bearer.strip_prefix("ncp_")?.split_once('.')?;
        if id.is_empty() || secret.is_empty() {
            return None;
        }
        let mut input = b"nocap pairing replace v1".to_vec();
        input.extend_from_slice(&sha256(code.trim().as_bytes()));
        input.extend_from_slice(id.as_bytes());
        input.extend_from_slice(&sha256(bearer.as_bytes()));
        Some((id, hex_lower(&sha256(&input))))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn sha256_known_answers() {
            for (input, expected) in [
                (
                    "",
                    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                ),
                (
                    "abc",
                    "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                ),
                (
                    "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                    "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
                ),
            ] {
                assert_eq!(hex_lower(&sha256(input.as_bytes())), expected);
            }
        }

        #[test]
        fn proof_binds_domain_invite_and_previous_device() {
            let proof = pairing_replace_proof("invite", Some("ncp_device.test-secret")).unwrap();
            assert_eq!(proof.0, "device");
            // Independent SHA-256 reference over the specified domain and binary digests.
            assert_eq!(
                proof.1,
                "1d7a7338fe6b1e31c31ce0d6000d235c083f4a9ccaa9cbd25ca82d40744cf865"
            );
            assert_eq!(
                Some(proof.clone()),
                pairing_replace_proof(" invite ", Some(" ncp_device.test-secret "))
            );
            for (code, bearer) in [
                ("other", "ncp_device.test-secret"),
                ("invite", "ncp_device.other"),
                ("invite", "ncp_other.test-secret"),
            ] {
                assert_ne!(
                    pairing_replace_proof(code, Some(bearer)).unwrap().1,
                    proof.1
                );
            }
            for invalid in [
                None,
                Some(" "),
                Some("other.secret"),
                Some("ncp_device"),
                Some("ncp_.secret"),
                Some("ncp_device."),
            ] {
                assert!(pairing_replace_proof("invite", invalid).is_none());
            }
        }
    }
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
