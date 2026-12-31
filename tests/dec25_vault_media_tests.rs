//! Vault, attachment, remote gateway and live-status regressions.
//!
//! `nocap` has no library target and `chat_api` leans on most of the crate root, so this file compiles the
//! real root instead of stubbing it. That also compiles the unit tests in `src/` into this binary; run only
//! the tests below with `cargo test --test dec25_vault_media_tests dec25::`.
//!
//! Every fixture is synthetic and lives in its own temporary directory.

#![allow(dead_code)]

include!("../src/main.rs");

mod dec25 {
    use crate::{
        chat_api::{self, StagedUploads, desktop_harness},
        harness::HarnessManager,
        models::ProviderKind,
        remote::{AuthenticatedDevice, BridgeFuture, RemoteAuthStore, RemoteBridge, build_remote_router},
        session_rich::RichItemAcc,
        sessions, vault,
    };
    use axum::{
        Router,
        body::{Body, Bytes, to_bytes},
        extract::{Request, ws::WebSocket},
        http::{HeaderMap, HeaderValue, StatusCode, header},
        response::Response,
    };
    use chat_protocol::*;
    use ruzstd::encoding::{CompressionLevel, compress_to_vec};
    use serde_json::{Value, json};
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        sync::{Arc, Mutex, Weak},
        time::{Duration, Instant, SystemTime},
    };
    use uuid::Uuid;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture";

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("nocap-dec25-{}", Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        fn path(&self, rel: &str) -> PathBuf { self.0.join(rel) }
        fn write(&self, rel: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
            let path = self.path(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }
    }
    impl Drop for TempDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    fn jsonl(rows: &[Value]) -> String { rows.iter().map(|r| format!("{r}\n")).collect() }
    fn zst(text: &str) -> Vec<u8> { compress_to_vec(text.as_bytes(), CompressionLevel::Fastest) }

    // ---- Vault ----

    fn claude_row(session: &str, second: u32, role: &str, content: Value) -> Value {
        json!({"type": role, "sessionId": session, "cwd": "/fixture/app", "timestamp": format!("2026-11-15T10:00:{second:02}Z"),
            "message": {"role": role, "id": format!("m{second}"), "model": "claude-fixture", "content": content}})
    }
    fn codex_row(second: u32, kind: &str, payload: Value) -> Value {
        json!({"timestamp": format!("2026-11-15T11:00:{second:02}Z"), "type": kind, "payload": payload})
    }
    fn codex_session(id: &str, prompt: &str) -> String {
        jsonl(&[
            codex_row(0, "session_meta", json!({"id": id, "cwd": "/fixture/app"})),
            codex_row(1, "response_item", json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt}]})),
            codex_row(2, "response_item", json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]})),
        ])
    }
    fn sync(t: &TempDir) -> vault::VaultSyncResult { vault::sync_vault_in(&t.path("home"), &t.path("vault"), false).unwrap() }
    fn archived(t: &TempDir, key: &str) -> Option<vault::VaultSessionRecord> { vault::get_vault_session_at(&t.path("vault"), key).unwrap() }
    fn texts<'a>(rec: &'a vault::VaultSessionRecord, role: &str) -> Vec<&'a str> {
        rec.turns.iter().filter(|t| t.role == role).map(|t| t.text.as_str()).collect()
    }
    fn quarantined(dir: &Path, name: &str) -> Vec<PathBuf> {
        let prefix = format!("{name}.corrupt.");
        fs::read_dir(dir).unwrap().flatten().map(|e| e.path())
            .filter(|p| p.file_name().unwrap().to_str().unwrap().starts_with(&prefix)).collect()
    }
    fn stamped_sources(t: &TempDir) -> Vec<String> {
        let manifest: Value = serde_json::from_slice(&fs::read(t.path("vault/manifest.json")).unwrap()).unwrap();
        manifest["source_stamps"].as_object().unwrap().keys().cloned().collect()
    }

    #[test]
    fn vault_keeps_claude_turns_that_mention_tool_results() {
        let t = TempDir::new();
        let ask = r#"Why does {"type":"tool_result","content":[]} fail to parse?"#;
        let answer = "Match on `\"tool_result\"`:\n```json\n{\"type\": \"tool_result\", \"tool_use_id\": \"x\"}\n```";
        let noise = "NOISE".repeat(60_000);
        t.write("home/.claude/projects/demo/c.jsonl", jsonl(&[
            claude_row("c", 1, "user", json!(ask)),
            claude_row("c", 2, "assistant", json!([{"type": "text", "text": answer}, {"type": "tool_use", "name": "Read", "input": {}}])),
            claude_row("c", 3, "user", json!([{"type": "tool_result", "content": noise}])),
            claude_row("c", 4, "user", json!([{"type": "tool_result", "content": noise}, {"type": "text", "text": "Now explain \"tool_result\" again"}])),
            claude_row("c", 5, "assistant", json!([{"type": "text", "text": "It carries tool output."}])),
        ]));
        sync(&t);
        let rec = archived(&t, "claude:c").expect("archived");
        assert_eq!(texts(&rec, "user"), [ask, "Now explain \"tool_result\" again"]);
        assert_eq!(texts(&rec, "assistant"), [answer, "It carries tool output."]);
        assert_eq!(rec.tool_calls, 1);
        assert!(!serde_json::to_string(&rec).unwrap().contains("NOISENOISE"));
    }

    #[test]
    fn vault_keeps_codex_turns_that_mention_row_types_and_still_counts_tools() {
        let t = TempDir::new();
        let ask = r#"Explain "function_call", "custom_tool_call", "function_call_output", "token_count" and "token_usage_record""#;
        let answer = r#"{"type":"function_call"} precedes {"type":"custom_tool_call_output"}; "token_count" and "token_usage_record" are usage."#;
        let noise = "NOISE".repeat(60_000);
        t.write("home/.codex/sessions/2026/11/15/rollout-x.jsonl", jsonl(&[
            codex_row(0, "session_meta", json!({"id": "x", "cwd": "/fixture/app"})),
            codex_row(1, "response_item", json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": ask}]})),
            codex_row(2, "response_item", json!({"type": "function_call", "name": "shell", "arguments": "{}"})),
            codex_row(3, "response_item", json!({"type": "function_call_output", "output": noise})),
            codex_row(4, "response_item", json!({"type": "custom_tool_call", "name": "apply_patch", "input": "x"})),
            codex_row(5, "response_item", json!({"type": "custom_tool_call_output", "output": noise})),
            codex_row(6, "event_msg", json!({"type": "token_count", "info": {"total": 1}})),
            codex_row(7, "response_item", json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": answer}]})),
        ]));
        sync(&t);
        let rec = archived(&t, "codex:x").expect("archived");
        assert_eq!((texts(&rec, "user"), texts(&rec, "assistant")), (vec![ask], vec![answer]));
        assert_eq!(rec.tool_calls, 2);
        assert_eq!(rec.turns.last().unwrap().tools, ["shell", "apply_patch"]);
        assert!(!serde_json::to_string(&rec).unwrap().contains("NOISENOISE"));
    }

    #[test]
    fn corrupt_month_shard_is_reported_and_quarantined_instead_of_overwritten() {
        let t = TempDir::new();
        t.write("home/.codex/sessions/a.jsonl", codex_session("a", "first prompt"));
        t.write("home/.codex/sessions/b.jsonl", codex_session("b", "second prompt"));
        sync(&t);
        let (months, name) = (t.path("vault/months"), "2026-11.jsonl.zst");
        let shard = months.join(name);
        let mut damaged = fs::read(&shard).unwrap();
        damaged.truncate(damaged.len() / 2);
        fs::write(&shard, &damaged).unwrap();

        assert!(["codex:a", "codex:b"].iter().any(|key| vault::get_vault_session_at(&t.path("vault"), key).is_err()));
        assert_eq!(fs::read(&shard).unwrap(), damaged, "reading must not touch the shard");

        t.write("home/.codex/sessions/c.jsonl", codex_session("c", "third prompt"));
        sync(&t);
        let kept = quarantined(&months, name);
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read(&kept[0]).unwrap(), damaged);
        assert_eq!(fs::metadata(&kept[0]).unwrap().permissions().mode() & 0o777, 0o600);
        // Sessions lost with the shard are archived again from transcripts that still exist.
        sync(&t);
        for key in ["codex:a", "codex:b", "codex:c"] { assert!(archived(&t, key).is_some(), "{key}"); }
    }

    #[test]
    fn a_flipped_byte_in_a_month_shard_is_detected() {
        let t = TempDir::new();
        t.write("home/.codex/sessions/a.jsonl", codex_session("a", "unique prompt with several distinct words"));
        sync(&t);
        let shard = t.path("vault/months/2026-11.jsonl.zst");
        let mut damaged = fs::read(&shard).unwrap();
        // The last four bytes are the frame checksum, so the payload still decodes but no longer matches.
        *damaged.last_mut().unwrap() ^= 0xFF;
        fs::write(&shard, &damaged).unwrap();
        t.write("home/.codex/sessions/b.jsonl", codex_session("b", "another prompt"));
        sync(&t);
        assert_eq!(quarantined(&t.path("vault/months"), "2026-11.jsonl.zst").len(), 1);
        for key in ["codex:a", "codex:b"] { assert!(archived(&t, key).is_some(), "{key}"); }
    }

    #[test]
    fn corrupt_manifest_is_quarantined_and_rebuilt_from_month_shards() {
        let t = TempDir::new();
        let sources = [
            t.write("home/.codex/sessions/a.jsonl", codex_session("a", "archived prompt")),
            t.write("home/.claude/projects/demo/c.jsonl", jsonl(&[
                claude_row("c", 1, "user", json!("claude prompt")), claude_row("c", 2, "assistant", json!([{"type": "text", "text": "Answer"}])),
            ])),
        ];
        sync(&t);
        // With the transcripts gone, the shards are the only copy left.
        for source in sources { fs::remove_file(source).unwrap(); }
        let (dir, damaged) = (t.path("vault"), b"{\"schema_version\":1,\"sessions\":{\"codex:a\":{".as_slice());
        fs::write(dir.join("manifest.json"), damaged).unwrap();

        let status = vault::get_vault_status_at(&dir);
        assert_eq!((status.total_sessions, status.total_user_turns), (2, 2));
        let manifest = vault::load_manifest_at(&dir);
        assert_eq!(manifest.sessions.keys().collect::<Vec<_>>(), ["claude:c", "codex:a"]);
        assert_eq!(manifest.sessions["codex:a"].first_prompt, "archived prompt");
        let kept = quarantined(&dir, "manifest.json");
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read(&kept[0]).unwrap(), damaged);
        assert!(serde_json::from_slice::<Value>(&fs::read(dir.join("manifest.json")).unwrap()).is_ok());
        assert_eq!(sync(&t).status.total_sessions, 2);
        assert!(archived(&t, "codex:a").is_some());
    }

    #[test]
    fn a_setting_saved_during_manifest_recovery_is_kept() {
        let t = TempDir::new();
        for i in 0..40 { t.write(&format!("home/.codex/sessions/{i}.jsonl"), codex_session(&format!("s{i}"), "prompt")); }
        sync(&t);
        let dir = t.path("vault");
        for round in 0..60 {
            let auto_sync = round % 2 == 0;
            fs::write(dir.join("manifest.json"), format!("{{\"schema_version\":1,\"auto_sync\":{},", !auto_sync)).unwrap();
            std::thread::scope(|s| {
                s.spawn(|| vault::get_vault_status_at(&dir));
                s.spawn(|| vault::update_vault_settings_at(&dir, Some(auto_sync), None, None).unwrap());
            });
            assert_eq!(vault::load_manifest_at(&dir).auto_sync, auto_sync, "round {round}");
        }
    }

    #[test]
    fn unreadable_transcripts_are_retried_until_they_can_be_archived() {
        let t = TempDir::new();
        let good = zst(&codex_session("z", "compressed prompt"));
        let source = t.write("home/.codex/archived_sessions/rollout-z.jsonl.zst", &good[..good.len() / 2]);
        sync(&t);
        assert!(archived(&t, "codex:z").is_none() && stamped_sources(&t).is_empty());
        assert_eq!(sync(&t).skipped_unchanged, 0, "a failed transcript is not marked as synced");
        fs::write(&source, &good).unwrap();
        assert_eq!(sync(&t).new_sessions, 1);
        assert_eq!(texts(&archived(&t, "codex:z").unwrap(), "user"), ["compressed prompt"]);
        assert_eq!((stamped_sources(&t).len(), sync(&t).skipped_unchanged), (1, 1));
    }

    #[test]
    fn search_snippets_survive_characters_that_grow_when_lowercased() {
        let t = TempDir::new();
        let prompt = format!("{} 한글검색어 needle tail", "İ".repeat(120));
        t.write("home/.codex/sessions/s.jsonl", codex_session("s", &prompt));
        sync(&t);
        for query in ["한글검색어", "needle", "NEEDLE"] {
            let hits = vault::search_vault_at(&t.path("vault"), query, None, 10).unwrap().hits;
            assert_eq!(hits.len(), 1, "{query}");
            assert!(hits[0].snippet.to_lowercase().contains(&query.to_lowercase()), "{query}: {}", hits[0].snippet);
        }
    }

    // ---- Attachments ----

    fn header_map(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (header::HeaderName::from_static(k), HeaderValue::from_str(v).unwrap())).collect()
    }
    fn percent(text: &str) -> String { text.bytes().map(|b| format!("%{b:02X}")).collect() }
    fn head(res: &Response, name: header::HeaderName) -> &str { res.headers().get(name).map_or("", |v| v.to_str().unwrap()) }
    async fn bytes(res: Response) -> Bytes { to_bytes(res.into_body(), usize::MAX).await.unwrap() }
    async fn body_json(res: Response) -> Value { serde_json::from_slice(&bytes(res).await).unwrap() }
    async fn upload(dir: &Path, name: &str, mime: &str, body: &[u8]) -> Value {
        let headers = header_map(&[("x-attachment-name", &percent(name)), ("content-type", mime)]);
        let res = desktop_harness::store_request(dir.to_owned(), headers, Bytes::copy_from_slice(body)).await;
        assert_eq!(res.status(), StatusCode::OK, "{name}");
        body_json(res).await
    }
    fn serve(dir: &Path, id: &str, range: Option<&str>) -> Response {
        desktop_harness::serve_attachment_file(dir, id, &range.map(|r| header_map(&[("range", r)])).unwrap_or_default())
    }

    #[tokio::test]
    async fn desktop_accepts_raw_json_files_and_the_legacy_json_envelope() {
        let t = TempDir::new();
        let dir = t.path("attachments");
        // The raw file looks exactly like an envelope, so only the header can tell them apart.
        let raw = br#"{"name":"x.png","mime":"image/png","data_base64":"AAAA"}"#;
        let file = upload(&dir, "config.json", "application/json", raw).await;
        assert_eq!((&file["name"], &file["mime"], &file["size"]), (&json!("config.json"), &json!("application/json"), &json!(raw.len())));
        assert_eq!(bytes(serve(&dir, file["id"].as_str().unwrap(), None)).await, raw.as_slice());

        let legacy = json!({"name": "note.txt", "mime": "text/plain", "data_base64": "aGVsbG8="}).to_string();
        let res = desktop_harness::store_request(dir.clone(), header_map(&[("content-type", "application/json")]), legacy.into()).await;
        assert_eq!(res.status(), StatusCode::OK);
        let legacy = body_json(res).await;
        assert_eq!(bytes(serve(&dir, legacy["id"].as_str().unwrap(), None)).await, b"hello".as_slice());
        let bad = desktop_harness::store_request(dir, header_map(&[("content-type", "application/json")]), Bytes::from_static(b"{\"ok\":true}")).await;
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn unicode_names_are_kept_for_display_but_never_reach_the_disk() {
        let t = TempDir::new();
        let dir = t.path("attachments");
        let nfd = "\u{1107}\u{1169}\u{1100}\u{1169}\u{1109}\u{1165}.pdf";
        for (sent, mime, body, shown, ascii) in [
            ("스크린샷.png", "image/png", PNG, "스크린샷.png", "image.png"),
            (nfd, "application/pdf", b"%PDF-1.7\nx".as_slice(), "보고서.pdf", "file.pdf"),
            ("../../비밀\\회의 \u{202E}기록\u{0007} 1.png", "image/png", PNG, "회의 기록 1.png", "1.png"),
            ("a/\u{202E}..png", "image/png", PNG, "image.png", "image.png"),
        ] {
            let file = upload(&dir, sent, mime, body).await;
            assert_eq!(file["name"], shown);
            let id = file["id"].as_str().unwrap();
            assert!(id.is_ascii() && Uuid::parse_str(&id[..36]).is_ok());
            assert_eq!(&id[36..], format!("-{ascii}"));
            assert_eq!(fs::metadata(dir.join(id)).unwrap().permissions().mode() & 0o777, 0o600);
            let disposition = head(&serve(&dir, id, None), header::CONTENT_DISPOSITION).to_owned();
            let (plain, encoded) = disposition.split_once("; filename*=UTF-8''").expect("RFC 5987 name");
            assert_eq!(plain, format!("inline; filename=\"{ascii}\""));
            assert!(encoded.is_ascii() && !encoded.contains([' ', '"', ';']));
            assert_eq!(desktop_harness::percent_decode_utf8(encoded), shown);
        }
        let file = upload(&dir, "스크린샷.png", "image/png", PNG).await;
        assert_eq!(
            head(&serve(&dir, file["id"].as_str().unwrap(), None), header::CONTENT_DISPOSITION),
            "inline; filename=\"image.png\"; filename*=UTF-8''%EC%8A%A4%ED%81%AC%EB%A6%B0%EC%83%B7.png",
        );
        let long = desktop_harness::display_filename(&"가".repeat(300), "txt", "file");
        assert_eq!(long, format!("{}.txt", "가".repeat(100)));
    }

    #[tokio::test]
    async fn large_files_stream_in_chunks_with_exact_ranges() {
        use futures_util::StreamExt;
        let t = TempDir::new();
        let dir = t.path("attachments");
        let data: Vec<u8> = (0..250_000u32).map(|i| b'a' + (i.wrapping_mul(2_654_435_761) >> 24) as u8 % 26).collect();
        let id = upload(&dir, "big.txt", "text/plain", &data).await["id"].as_str().unwrap().to_owned();

        let full = serve(&dir, &id, None);
        assert_eq!((full.status(), head(&full, header::CONTENT_LENGTH)), (StatusCode::OK, "250000"));
        assert_eq!(head(&full, header::ACCEPT_RANGES), "bytes");
        let chunks: Vec<Bytes> = full.into_body().into_data_stream().map(Result::unwrap).collect().await;
        assert!(chunks.len() >= 4 && chunks.iter().all(|c| c.len() <= 65_536));
        assert_eq!(chunks.concat(), data);

        let mid = serve(&dir, &id, Some("bytes=70001-200000"));
        assert_eq!((mid.status(), head(&mid, header::CONTENT_LENGTH)), (StatusCode::PARTIAL_CONTENT, "130000"));
        assert_eq!(head(&mid, header::CONTENT_RANGE), "bytes 70001-200000/250000");
        assert_eq!(bytes(mid).await, data[70_001..=200_000]);
        assert_eq!(bytes(serve(&dir, &id, Some("bytes=-10"))).await, data[249_990..]);

        let beyond = serve(&dir, &id, Some("bytes=250000-"));
        assert_eq!((beyond.status(), head(&beyond, header::CONTENT_RANGE)), (StatusCode::RANGE_NOT_SATISFIABLE, "bytes */250000"));
        assert!(bytes(beyond).await.is_empty());
    }

    #[tokio::test]
    async fn a_file_that_shrinks_mid_download_fails_instead_of_ending_early() {
        let t = TempDir::new();
        let dir = t.path("attachments");
        let id = upload(&dir, "big.txt", "text/plain", &[b'a'; 200_000]).await["id"].as_str().unwrap().to_owned();
        let res = serve(&dir, &id, None);
        fs::OpenOptions::new().write(true).open(dir.join(&id)).unwrap().set_len(1_000).unwrap();
        assert!(to_bytes(res.into_body(), usize::MAX).await.is_err());
    }

    #[tokio::test]
    async fn expired_attachments_are_swept_periodically_until_the_owner_is_dropped() {
        let t = TempDir::new();
        let dir = t.path("attachments");
        let fresh = upload(&dir, "fresh.png", "image/png", PNG).await["id"].as_str().unwrap().to_owned();
        let owner = Arc::new(());
        let sweeper = tokio::spawn(desktop_harness::sweep_while_alive(
            Arc::downgrade(&owner), dir.clone(), Duration::from_millis(20), Duration::from_secs(3600),
        ));
        // Two rounds, so the second file can only be removed by a later tick.
        for name in ["old-1.png", "old-2.png"] {
            let old = upload(&dir, name, "image/png", PNG).await["id"].as_str().unwrap().to_owned();
            fs::File::options().write(true).open(dir.join(&old)).unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(7200)).unwrap();
            tokio::time::timeout(Duration::from_secs(10), async {
                while dir.join(&old).exists() { tokio::time::sleep(Duration::from_millis(5)).await; }
            }).await.expect("expired file removed");
        }
        assert!(dir.join(fresh).exists());
        drop(owner);
        tokio::time::timeout(Duration::from_secs(10), sweeper).await.expect("sweeper stops").unwrap();
    }

    // ---- Remote gateway ----

    fn pair(auth: &RemoteAuthStore, allow_write: bool) -> String {
        let invite = auth.create_invite_with("https://fixture.invalid", 60, allow_write, false, true);
        auth.redeem_invite(&invite.code, "Fixture").unwrap().bearer_token
    }
    async fn call(router: &Router, token: &str, method: &str, path: &str, headers: &[(&str, &str)], body: impl Into<Body>) -> Response {
        let mut req = Request::builder().method(method).uri(path).header("authorization", format!("Bearer {token}"));
        for (k, v) in headers { req = req.header(*k, *v); }
        let mut service = router.clone().into_service::<Body>();
        tower_service_call(&mut service, req.body(body.into()).unwrap()).await
    }
    async fn tower_service_call<S: axum::ServiceExt<Request>>(service: &mut S, req: Request) -> S::Response
    where S::Error: std::fmt::Debug { service.call(req).await.unwrap() }

    fn thread(id: &str, shared: bool, attachment: &str) -> ThreadSnapshot {
        let settings = serde_json::to_value(ProviderSettings::default_for(Provider::Claude)).unwrap();
        let now = "2026-12-25T00:00:00Z";
        serde_json::from_value(json!({
            "thread": {"thread_id": id, "provider": "claude", "title": id, "status": "idle", "settings": settings,
                "epoch": "e", "last_seq": 1, "updated_at": now, "remote_shared": shared},
            "items": [{"id": "u1", "role": "user", "kind": "message", "text": "look", "timestamp": now,
                "metadata": {"attachments": [{"id": attachment, "name": "image.png"}]}}],
            "pending_approvals": [], "epoch": "e", "seq": 1,
        })).unwrap()
    }

    #[tokio::test]
    async fn paired_devices_reach_only_shared_or_staged_attachments() {
        let t = TempDir::new();
        let dir = t.path("attachments");
        let mut ids = Vec::new();
        for _ in 0..3 { ids.push(upload(&dir, "a.png", "image/png", PNG).await["id"].as_str().unwrap().to_owned()); }
        let [shared, private, loose] = &ids[..] else { unreachable!() };
        let threads = json!({"version": 1, "threads": [thread("shared", true, shared), thread("private", false, private)]});
        let store = t.write("threads.json", threads.to_string());
        let harness = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy")
            .with_workspace_home(t.path("home")).with_persistence(store);
        assert_eq!(harness.list_threads().len(), 2, "fixture restored");

        let auth = RemoteAuthStore::new();
        let (writer, viewer, other_writer) = (pair(&auth, true), pair(&auth, false), pair(&auth, true));
        let bridge = chat_api::remote_bridge_with(Weak::new(), &harness, auth.clone(), dir.clone(), Arc::default());
        let router = build_remote_router(auth, bridge);
        let get = async |token: &str, id: &str| call(&router, token, "GET", &format!("/api/remote/attachments/{id}"), &[], "").await;

        for token in [&writer, &viewer] {
            let ok = get(token, shared).await;
            assert_eq!(ok.status(), StatusCode::OK);
            assert_eq!(bytes(ok).await, PNG);
            for id in [private, loose] {
                let denied = get(token, id).await;
                assert_eq!(denied.status(), StatusCode::NOT_FOUND);
                assert_eq!(body_json(denied).await, json!({"error": "attachment_not_found"}));
            }
        }

        // A named `.json` body is the file itself, and stays staged for the device that sent it only.
        let raw = br#"{"ok":true}"#.as_slice();
        let named = [("x-attachment-name", "config.json"), ("content-type", "application/json")];
        let res = call(&router, &writer, "POST", "/api/remote/attachments", &named, raw).await;
        assert_eq!(res.status(), StatusCode::OK);
        let staged = body_json(res).await;
        assert_eq!(staged["name"], "config.json");
        let staged = staged["id"].as_str().unwrap();
        assert_eq!(bytes(get(&writer, staged).await).await, raw);
        for token in [&viewer, &other_writer] { assert_eq!(get(token, staged).await.status(), StatusCode::NOT_FOUND); }
        assert_eq!(call(&router, &viewer, "POST", "/api/remote/attachments", &named, raw).await.status(), StatusCode::FORBIDDEN);

        let legacy = json!({"name": "note.txt", "mime": "text/plain", "data_base64": "aGVsbG8="}).to_string();
        let res = call(&router, &writer, "POST", "/api/remote/attachments", &[("content-type", "application/json")], legacy).await;
        assert_eq!(res.status(), StatusCode::OK);
        let legacy = body_json(res).await;
        assert_eq!(bytes(get(&writer, legacy["id"].as_str().unwrap()).await).await, b"hello".as_slice());

        // Someone else's upload cannot be pulled into a shared thread either.
        let turn = json!({"prompt": "hi", "command_id": "c1", "attachments": [{"id": private}]}).to_string();
        let res = call(&router, &writer, "POST", "/api/remote/threads/shared/turns", &[("content-type", "application/json")], turn).await;
        assert!(res.status().is_client_error());
        assert_eq!(body_json(res).await["error"], "attachment_not_found");

        // Access follows the current share state.
        harness.set_remote_shared("shared", false).unwrap();
        harness.set_remote_shared("private", true).unwrap();
        for token in [&writer, &viewer] {
            assert_eq!((get(token, shared).await.status(), get(token, private).await.status()), (StatusCode::NOT_FOUND, StatusCode::OK));
        }
        harness.shutdown().await;
    }

    #[test]
    fn staged_uploads_expire_and_stay_bounded() {
        let (staged, start) = (StagedUploads::default(), Instant::now());
        staged.record("phone", "first", start);
        let almost = start + StagedUploads::TTL - Duration::from_secs(1);
        assert!(staged.contains("phone", "first", almost) && !staged.contains("tablet", "first", almost));
        assert!(!staged.contains("phone", "first", start + StagedUploads::TTL));
        for i in 0..=StagedUploads::MAX { staged.record("phone", &i.to_string(), start + Duration::from_millis(i as u64)); }
        let now = start + Duration::from_secs(1);
        assert!(!staged.contains("phone", "0", now), "oldest is evicted");
        assert!((1..=StagedUploads::MAX).all(|i| staged.contains("phone", &i.to_string(), now)));
    }

    type Bf<'a, T> = BridgeFuture<'a, T>;
    fn unsupported<'a, T: Send + 'a>() -> Bf<'a, Result<T, String>> { Box::pin(async { Err("unsupported".into()) }) }

    /// Records queued prompts; the first `failures` attempts fail.
    #[derive(Default)]
    struct QueueBridge { queued: Mutex<Vec<String>>, failures: Mutex<usize>, looking_up: tokio::sync::Notify, found: Option<tokio::sync::Notify> }
    impl RemoteBridge for QueueBridge {
        fn capabilities(&self) -> Bf<'_, Vec<ProviderCapabilities>> { Box::pin(async { Vec::new() }) }
        fn cook_order(&self) -> Bf<'_, Vec<CookOrderProjection>> { Box::pin(async { Vec::new() }) }
        fn list_threads(&self) -> Bf<'_, Vec<HarnessThreadSummary>> { Box::pin(async { Vec::new() }) }
        fn get_snapshot(&self, _: String) -> Bf<'_, Option<ThreadSnapshot>> { Box::pin(async { None }) }
        fn queue_session_prompt(&self, _: AuthenticatedDevice, _: Provider, _: String, prompt: String) -> Bf<'_, Result<String, String>> {
            Box::pin(async move {
                tokio::task::yield_now().await;
                if let Some(found) = &self.found { self.looking_up.notify_one(); found.notified().await; }
                let mut failures = self.failures.lock().unwrap();
                if *failures > 0 { *failures -= 1; return Err("busy".into()); }
                let mut queued = self.queued.lock().unwrap();
                queued.push(prompt);
                Ok(format!("queued {}", queued.len()))
            })
        }
        fn create_thread(&self, _: AuthenticatedDevice, _: Provider, _: Option<String>, _: Option<String>, _: Option<ProviderSettings>, _: Option<String>, _: String) -> Bf<'_, Result<HarnessThreadSummary, String>> { unsupported() }
        fn send_turn(&self, _: AuthenticatedDevice, _: String, _: String, _: Option<ProviderSettings>, _: String) -> Bf<'_, Result<Option<String>, String>> { unsupported() }
        fn steer_turn(&self, _: AuthenticatedDevice, _: String, _: String, _: String, _: String) -> Bf<'_, Result<(), String>> { unsupported() }
        fn interrupt_turn(&self, _: AuthenticatedDevice, _: String, _: Option<String>, _: String) -> Bf<'_, Result<(), String>> { unsupported() }
        fn resolve_approval(&self, _: AuthenticatedDevice, _: String, _: ApprovalResolution) -> Bf<'_, Result<(), String>> { unsupported() }
        fn activate_codex_account(&self, _: String) -> Bf<'_, Result<String, String>> { unsupported() }
        fn handle_ws(&self, _: WebSocket, _: AuthenticatedDevice, _: tokio::sync::broadcast::Receiver<String>) -> Bf<'_, ()> { Box::pin(async {}) }
    }

    #[tokio::test]
    async fn bootstrap_varies_by_device_and_encoding() {
        let auth = RemoteAuthStore::new();
        let token = pair(&auth, false);
        let router = build_remote_router(auth, Arc::new(QueueBridge::default()));
        for encoding in [vec![], vec![("accept-encoding", "gzip")]] {
            let first = call(&router, &token, "GET", "/api/remote/bootstrap", &encoding, "").await;
            assert_eq!(first.status(), StatusCode::OK);
            let etag = head(&first, header::ETAG).to_owned();
            let mut conditional = encoding.clone();
            conditional.push(("if-none-match", &etag));
            let cached = call(&router, &token, "GET", "/api/remote/bootstrap", &conditional, "").await;
            assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
            for res in [first, cached] {
                let vary: Vec<_> = res.headers().get_all(header::VARY).iter().collect();
                assert_eq!(vary, ["Authorization, Accept-Encoding"]);
            }
        }
    }

    #[tokio::test]
    async fn queued_prompts_are_deduplicated_by_command_id() {
        let auth = RemoteAuthStore::new();
        let (phone, tablet) = (pair(&auth, true), pair(&auth, true));
        let bridge = Arc::new(QueueBridge::default());
        let router = build_remote_router(auth, bridge.clone());
        let queue = async |token: &str, body: Value| {
            let res = call(&router, token, "POST", "/api/remote/sessions/codex/s1/queue", &[("content-type", "application/json")], body.to_string()).await;
            (res.status(), body_json(res).await)
        };
        let count = || bridge.queued.lock().unwrap().len();

        let same = json!({"prompt": "run tests", "command_id": "c1"});
        let (a, b) = tokio::join!(queue(&phone, same.clone()), queue(&phone, same.clone()));
        assert_eq!(a, (StatusCode::OK, json!({"ok": true, "message": "queued 1"})));
        assert_eq!((&b, &queue(&phone, same.clone()).await, count()), (&a, &a, 1));

        let (status, body) = queue(&phone, json!({"prompt": "other", "command_id": "c1"})).await;
        assert_eq!((status, &body["error"], count()), (StatusCode::CONFLICT, &json!("command_id_conflict"), 1));

        // Ids belong to one device, and requests without an id are never merged.
        assert_eq!((queue(&tablet, same).await.0, count()), (StatusCode::OK, 2));
        for _ in 0..2 { queue(&phone, json!({"prompt": "run tests"})).await; }
        assert_eq!(count(), 4);

        // A failure is not remembered, so the retry runs.
        *bridge.failures.lock().unwrap() = 1;
        let retry = json!({"prompt": "again", "command_id": "c2"});
        assert_eq!((queue(&phone, retry.clone()).await.0, count()), (StatusCode::CONFLICT, 4));
        assert_eq!((queue(&phone, retry).await.0, count()), (StatusCode::OK, 5));
    }

    #[tokio::test]
    async fn revoking_a_device_stops_the_prompt_it_is_queueing() {
        let auth = RemoteAuthStore::new();
        let phone = pair(&auth, true);
        let device = auth.verify_bearer(&[&format!("Bearer {phone}")]).unwrap().device_id;
        let bridge = Arc::new(QueueBridge { found: Some(tokio::sync::Notify::new()), ..Default::default() });
        let router = build_remote_router(auth.clone(), bridge.clone());
        let body = json!({"prompt": "run tests", "command_id": "c1"}).to_string();
        let send = call(&router, &phone, "POST", "/api/remote/sessions/codex/s1/queue", &[("content-type", "application/json")], body);
        let revoke = async { bridge.looking_up.notified().await; assert!(auth.revoke_device(&device)); };
        let (res, ()) = tokio::join!(send, revoke);
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        // The session is found only now. The request outlives its connection, but not the pairing.
        bridge.found.as_ref().unwrap().notify_one();
        for _ in 0..50 { tokio::task::yield_now().await; }
        assert_eq!(bridge.queued.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn recent_alerts_keep_bursts_up_to_128() {
        let t = TempDir::new();
        let harness = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy").with_workspace_home(t.path("home"));
        let bridge = chat_api::remote_bridge_with(Weak::new(), &harness, RemoteAuthStore::new(), t.path("attachments"), Arc::default());
        let publish = |n: usize| for i in 0..n {
            harness.mobile_alerts().publish(MobileAlertCategory::QuotaReset, None, &format!("Alert {i}"), "body", MobileAlertTarget::Quotas);
        };
        publish(100);
        assert_eq!(bridge.recent_alerts().await.len(), 100);
        publish(100);
        let alerts = bridge.recent_alerts().await;
        assert_eq!((alerts.len(), alerts[0].seq, alerts[127].seq), (128, 73, 200));
    }

    // ---- Session status and diffs ----

    /// Writes one transcript last touched `age` seconds ago and reads its summary back.
    fn summary(provider: ProviderKind, rows: &[Value], age: u64) -> sessions::SessionSummary {
        let t = TempDir::new();
        let path = t.write(match provider {
            ProviderKind::Claude => ".claude/projects/demo/s.jsonl",
            ProviderKind::Codex => ".codex/sessions/day/s.jsonl",
            ProviderKind::Antigravity => ".gemini/antigravity/brain/s/.system_generated/logs/transcript.jsonl",
        }, jsonl(rows));
        fs::File::options().write(true).open(path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        let options = sessions::SessionSearchOptions { scope: sessions::SessionSearchScope::All, provider: Some(provider), limit: 5, include_background: true, visible: &|_| true };
        sessions::search_fixture_sessions(&t.0, "Review changes", options).pop().expect("session found").summary
    }
    fn state(s: &sessions::SessionSummary) -> (&str, bool, Option<&str>) { (&s.status, s.turn_completed, s.live_activity.as_deref()) }

    #[test]
    fn aborted_claude_turns_are_not_active() {
        let base = [
            json!({"type": "user", "message": {"role": "user", "content": "Review changes"}}),
            json!({"type": "assistant", "message": {"role": "assistant", "stop_reason": "tool_use",
                "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "cargo test"}}]}}),
        ];
        let after = |row: Value| summary(ProviderKind::Claude, &[base.to_vec(), vec![row]].concat(), 5);
        let running = summary(ProviderKind::Claude, &base, 5);
        assert!(running.status == "active" && running.live_activity.is_some());
        for aborted in [
            json!({"type": "user", "message": {"role": "user", "content": "[Request interrupted by user]"}}),
            json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": "[Request interrupted by user for tool use]"}]}}),
            json!({"type": "system", "subtype": "api_error", "level": "error"}),
            json!({"type": "system", "subtype": "api_error", "level": "error", "retryInMs": 500.0, "retryAttempt": 10, "maxRetries": 10}),
        ] { assert_eq!(state(&after(aborted.clone())), ("recent", false, None), "{aborted}"); }
        let retrying = after(json!({"type": "system", "subtype": "api_error", "level": "error", "retryInMs": 500.0, "retryAttempt": 1, "maxRetries": 10}));
        assert_eq!(retrying.status, "active");
    }

    #[test]
    fn codex_errors_end_the_turn_unless_they_will_be_retried() {
        let after = |payload: Value| summary(ProviderKind::Codex, &[
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": "Review changes"}}),
            json!({"type": "response_item", "payload": {"type": "function_call", "name": "shell", "arguments": "{}"}}),
            json!({"type": "event_msg", "payload": payload}),
        ], 5);
        assert_eq!(state(&after(json!({"type": "error", "message": "stream disconnected"}))), ("recent", false, None));
        assert_eq!(state(&after(json!({"type": "error", "message": "usage limit", "will_retry": false}))), ("recent", false, None));
        assert_eq!(after(json!({"type": "error", "message": "stream disconnected", "will_retry": true})).status, "active");
    }

    #[test]
    fn antigravity_errors_hide_the_previous_activity() {
        let rows = [
            json!({"type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "Review changes"}),
            json!({"type": "PLANNER_RESPONSE", "content": "", "tool_calls": [{"name": "run_command", "args": {"CommandLine": "cargo test"}}]}),
        ];
        assert!(summary(ProviderKind::Antigravity, &rows, 5).live_activity.is_some());
        let failed = [rows.to_vec(), vec![json!({"type": "ERROR_MESSAGE", "content": "quota exceeded"})]].concat();
        assert_eq!(summary(ProviderKind::Antigravity, &failed, 5).live_activity, None);
    }

    #[test]
    fn padded_async_launch_status_still_counts_as_background_work() {
        // Old enough that only the pending task can keep the session active.
        let with_status = |status: &str| summary(ProviderKind::Claude, &[
            json!({"type": "user", "message": {"role": "user", "content": "Review changes"}}),
            json!({"type": "user", "toolUseResult": {"status": status, "agentId": "a1"},
                "message": {"role": "user", "content": [{"type": "tool_result", "content": "started"}]}}),
            json!({"type": "assistant", "message": {"role": "assistant", "content": "Waiting", "stop_reason": "end_turn"}}),
        ], 600).status;
        assert_eq!((with_status(" async_launched ").as_str(), with_status("async_launched").as_str()), ("active", "active"));
        assert_ne!(with_status("completed"), "active");
    }

    #[test]
    fn newline_only_edits_produce_a_diff_and_no_op_edits_do_not() {
        let diff = |old: &str, new: &str| {
            let mut acc = RichItemAcc::new("s".into(), "2026-12-25T00:00:00Z".into());
            acc.observe_claude_line(&json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "t1", "name": "Edit", "input": {"file_path": "/fixture/a.txt", "old_string": old, "new_string": new}},
            ]}}).to_string());
            acc.finish().0.into_iter().find_map(|item| item.diff)
        };
        let marker = "\\ No newline at end of file";
        let added = diff("hello", "hello\n").expect("diff");
        assert!(added.ends_with(&format!("-hello\n{marker}\n+hello")), "{added}");
        let removed = diff("hello\n", "hello").expect("diff");
        assert!(removed.ends_with(&format!("-hello\n+hello\n{marker}")), "{removed}");
        assert_eq!(diff("hello", "hello"), None);
        assert!(!diff("a", "b").expect("diff").contains(marker));
    }
}
