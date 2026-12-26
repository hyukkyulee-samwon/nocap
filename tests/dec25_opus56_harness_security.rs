//! Adversarial end-to-end checks of the chat harness, its workspace guards and the remote gateway.
//!
//! Like `dec25_vault_media_tests.rs`, this compiles the real crate root, so the unit tests in `src/` run in this binary
//! too. Run only the tests below with `cargo test --test dec25_opus56_harness_security opus56_harness_sec::`.
//!
//! Nothing here reaches a real CLI, login, home directory or network. `codex`, `claude` and `agy` are shell scripts that
//! log what they are sent, and every fixture lives in its own temporary directory. Code that looks up `$HOME` or `$TMPDIR`
//! by itself is run in a child process that has its own (see `sandbox`).

#![allow(dead_code)]

include!("../src/main.rs");

mod opus56_harness_sec {
    use crate::{
        api_credits::ApiCreditsManager,
        chat_api::{self, StagedUploads, desktop_harness},
        harness::{ClaudeApiLaunchEnv, HarnessManager, NativeApiModelResponse, NativeApiStreamChunk, ReplayResult, commands::workspace_files},
        models::{ApiCreditVaultMeta, PersistedStore, ProviderKind},
        remote::{RemoteAuthStore, build_remote_router},
        store::Store,
    };
    use axum::{
        Router,
        body::{Body, Bytes, to_bytes},
        extract::Request,
        http::{HeaderMap, HeaderName, HeaderValue},
        response::Response,
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use chat_protocol::*;
    use chrono::{DateTime, Utc};
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use std::{
        collections::HashMap,
        fs,
        io::{ErrorKind, Write},
        os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink},
        path::{Path, PathBuf},
        sync::{Arc, Mutex, Weak},
        time::{Duration, Instant},
    };
    use tokio::{
        io::DuplexStream,
        sync::{Notify, mpsc::unbounded_channel},
    };
    use tokio_tungstenite::{
        WebSocketStream,
        tungstenite::{self, Message, client::IntoClientRequest},
    };
    use uuid::Uuid;

    /// How long a stopped Codex thread waits for its `turn/completed`: `SETTLE_GRACE` in `src/harness/codex.rs` under test.
    const GRACE: Duration = Duration::from_millis(200);
    /// How long an idle CLI may go on writing its transcript: `TRANSCRIPT_GRACE` in `src/harness/mod.rs` under test.
    const TRANSCRIPT: Duration = Duration::from_millis(100);
    const ALL: [(Provider, &str); 3] = [(Provider::Codex, "codex"), (Provider::Claude, "claude"), (Provider::Antigravity, "agy")];

    // ---- Fixtures ----

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("nocap-opus56-sec-{}", Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            // macOS reaches its temporary directory through a symlink, and the harness reports canonical paths.
            Self(dir.canonicalize().unwrap())
        }
        fn path(&self, rel: &str) -> PathBuf { self.0.join(rel) }
        fn write(&self, rel: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
            let path = self.path(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }
        fn read(&self, rel: &str) -> String { fs::read_to_string(self.path(rel)).unwrap_or_default() }
    }
    impl Drop for TempDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    /// Where [`CLI`] is installed. macOS vets every new executable for seconds before it first runs, longer than the harness
    /// waits for some of them, so tests link to one copy that has run before. It is removed with the last test that uses it.
    fn installed_cli() -> PathBuf {
        static SHARED: Mutex<Weak<TempDir>> = Mutex::new(Weak::new());
        fn install() -> Arc<TempDir> {
            let mut shared = SHARED.lock().unwrap();
            if let Some(dir) = shared.upgrade() { return dir; }
            let dir = Arc::new(TempDir::new());
            let cli = dir.write("cli", CLI);
            fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(std::process::Command::new(cli).status().unwrap().success());
            *shared = Arc::downgrade(&dir);
            dir
        }
        thread_local!(static IN_USE: Arc<TempDir> = install()); // Every test has a thread to itself.
        std::env::var_os(SANDBOX_CLI).map_or_else(|| IN_USE.with(|dir| dir.path("cli")), PathBuf::from)
    }

    const SANDBOX: &str = "NOCAP_OPUS56_SANDBOX";
    const SANDBOX_CLI: &str = "NOCAP_OPUS56_CLI";
    /// Runs `test` in a child process with a `$HOME` and `$TMPDIR` of its own. The child gets its directory, and the parent
    /// gets nothing once the child has passed.
    fn sandbox(test: &str) -> Option<PathBuf> {
        if let Some(dir) = std::env::var_os(SANDBOX) { return Some(dir.into()); }
        let dir = TempDir::new();
        for name in ["home", "tmp"] { fs::create_dir(dir.path(name)).unwrap(); }
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args([&format!("opus56_harness_sec::{test}"), "--exact", "--nocapture"])
            .env(SANDBOX, &dir.0).env(SANDBOX_CLI, installed_cli()).env("HOME", dir.path("home")).env("TMPDIR", dir.path("tmp"))
            .output().unwrap();
        let log = [run.stdout, run.stderr].map(|s| String::from_utf8_lossy(&s).into_owned()).concat();
        assert!(run.status.success() && log.contains("1 passed"), "{log}");
        None
    }

    fn uid() -> String { Uuid::new_v4().to_string() }

    /// Polls until `ready` gives a value. The limit is only there to end a failing test.
    async fn eventually<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
        let limit = Instant::now() + Duration::from_secs(25);
        loop {
            if let Some(value) = ready() { return value; }
            assert!(Instant::now() < limit, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Repeats a run that proves nothing because the machine was too busy to keep its timing, which `attempt` reports as `false`.
    async fn conclusive(mut attempt: impl AsyncFnMut() -> bool) {
        for _ in 0..12 { if attempt().await { return; } }
        panic!("the machine was too busy for every run");
    }

    /// Whether process `pid` still exists. Signal 0 is never delivered.
    fn alive(pid: i32) -> bool {
        unsafe extern "C" { fn kill(pid: i32, sig: i32) -> i32; }
        unsafe { kill(pid, 0) == 0 }
    }
    async fn exits(pid: i32) { eventually(&format!("process {pid} to exit"), || (!alive(pid)).then_some(())).await }

    /// Stands in for `codex app-server`, `claude -p` or `agy`, whichever name it is started by, and logs its arguments and all
    /// it reads beside that name. The prompt decides how a turn goes on: `[hold]` lets the test answer (see [`Held`]), `[open]`
    /// leaves a Codex turn running, and anything else is answered at once.
    const CLI: &str = r#"#!/bin/sh
name=${0##*/}
root=${0%/*}
n=0
log() { printf '%s %s\n' "$$" "$2" >> "$root/$name.$1"; }
hold() {
  mkfifo "$root/$1"
  exec 3< "$root/$1"
  while IFS= read -r frame <&3; do printf '%s\n' "$frame"; done
  exec 3<&-
}
case $name in
codex)
  log launches "$*"
  while IFS= read -r line; do
    log wire "$line"
    # Neither notifications nor answers to our own requests need a reply.
    case $line in *'"id":'*'"method":'*) ;; *) continue ;; esac
    id=${line#*'"id":'}
    thread=${line#*'"threadId":"'}
    thread=${thread%%\"*}
    n=$((n + 1))
    turn=
    result='{}'
    case $line in
      *'"method":"model/list"'*) IFS= read -r result < "$root/codex.models" ;;
      *'"method":"skills/list"'*) IFS= read -r result < "$root/codex.skills" ;;
      *'"method":"thread/start"'*)
        model=gpt-fixture
        case $line in *'"model":"'*) model=${line#*'"model":"'} ;; esac
        result='{"model":"'${model%%\"*}'","thread":{"id":"thread-'$$-$n'"}}' ;;
      *'"method":"thread/resume"'*) result='{"thread":{"id":"'$thread'"}}' ;;
      *'"method":"turn/start"'*)
        turn=turn-$$-$n
        result='{"turn":{"id":"'$turn'"}}' ;;
    esac
    printf '{"id":%s,"result":%s}\n' "${id%%[!0-9]*}" "$result"
    case $turn,$line in
      ,* | *'[open]'*) ;;
      *'[hold]'*) hold "$turn" ;;
      *) printf '{"method":"turn/completed","params":{"threadId":"%s","turn":{"id":"%s","status":"completed"}}}\n' "$thread" "$turn" ;;
    esac
  done ;;
claude)
  key=-
  case ${ANTHROPIC_API_KEY-} in fixture-*) key=$ANTHROPIC_API_KEY ;; esac
  case " $* " in
    *' --version '*) echo '2.9.0 (Claude Code)'; exit ;;
    # Started to ask for the models, not for a thread.
    *' --no-session-persistence '*) name=probe ;;
  esac
  log launches "$* key=$key"
  session=claude-$$
  for arg; do case $arg in --resume=*) session=${arg#*=} ;; esac; done
  while IFS= read -r line; do
    log wire "$line"
    case $line in
      *'"type":"control_request"'*)
        id=${line#*'"request_id":"'}
        result='{}'
        case $line in *'"subtype":"initialize"'*) IFS= read -r result < "$root/claude.models" ;; esac
        printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":%s}}\n' "${id%%\"*}" "$result" ;;
      *'"type":"user"'*)
        n=$((n + 1))
        printf '{"type":"system","subtype":"init","session_id":"%s"}\n' "$session"
        case $line in
          *'[hold]'*) hold "held-$$-$n" ;;
          *)
            printf '{"type":"assistant","message":{"id":"m-%s-%s","content":[{"type":"text","text":"Answer %s"}]}}\n' "$$" "$n" "$n"
            printf '{"type":"result","subtype":"success","is_error":false,"result":"Answer %s"}\n' "$n" ;;
        esac ;;
    esac
  done ;;
agy)
  if [ "$1" = models ]; then echo 'gemini-4-neon    Gemini 4 Neon'; exit; fi
  log launches "$*"
  session=agy-$$
  for arg; do case $arg in --conversation=*) session=${arg#*=} ;; esac; done
  printf '{"event":"init","conversation_id":"%s","init":{}}\n' "$session"
  while IFS= read -r line; do
    log wire "$line"
    case $line in *'"event":"user"'*) ;; *) continue ;; esac
    n=$((n + 1))
    case $line in
      *'[hold]'*) hold "held-$$-$n" ;;
      *) printf '{"event":"result","result":{"conversation_id":"%s","status":"success","response":"Answer %s"}}\n' "$session" "$n" ;;
    esac
  done ;;
esac
"#;

    /// The writing end of a held turn: what is sent here comes out of the CLI. Dropping it ends the hold.
    struct Held(fs::File);
    impl Held {
        async fn open(path: PathBuf) -> Self {
            // Without this the call would block the runtime until the CLI opens its end. With it, it fails until then.
            const O_NONBLOCK: i32 = if cfg!(target_os = "linux") { 0o4000 } else { 0x4 };
            let open = || fs::OpenOptions::new().write(true).custom_flags(O_NONBLOCK).open(&path).ok();
            Self(eventually("the CLI to hold its turn", open).await)
        }
        async fn send(&mut self, frames: impl IntoIterator<Item = Value>) {
            let lines: String = frames.into_iter().map(|f| format!("{f}\n")).collect();
            let mut left = lines.as_bytes();
            while !left.is_empty() {
                match self.0.write(left) {
                    Ok(n) => left = &left[n..],
                    Err(e) if e.kind() == ErrorKind::WouldBlock => tokio::time::sleep(Duration::from_millis(1)).await,
                    Err(e) => panic!("the held CLI is gone: {e}"),
                }
            }
        }
    }

    /// A Codex turn and the notifications that can reach it.
    struct Turn { thread: String, id: String }
    impl Turn {
        fn frame(&self, method: &str, mut params: Value) -> Value {
            params["threadId"] = json!(self.thread);
            json!({"method": method, "params": params})
        }
        /// A notification that names this turn.
        fn own(&self, method: &str, mut params: Value) -> Value {
            params["turnId"] = json!(self.id);
            self.frame(method, params)
        }
        fn starts(&self) -> Value { self.frame("turn/started", json!({"turn": {"id": self.id}})) }
        fn status(&self, status: Value) -> Value { self.frame("thread/status/changed", json!({"status": status})) }
        fn stops(&self, kind: &str) -> Value { self.status(json!({"type": kind})) }
        fn error(&self, message: &str, retry: bool) -> Value {
            self.own("error", json!({"willRetry": retry, "error": {"message": message}}))
        }
        fn begins(&self, item: &str) -> Value { self.own("item/started", command(item)) }
        fn ends(&self, item: &str) -> Value { self.own("item/completed", command(item)) }
        fn answers(&self) -> Value { self.own("item/completed", json!({"item": {"type": "agentMessage", "id": "answer", "text": "Done."}})) }
        fn output(&self, method: &str, item: &str) -> Value { self.own(method, json!({"itemId": item, "delta": "."})) }
        fn completes(&self, status: &str, error: Option<&str>) -> Value {
            self.frame("turn/completed", json!({"turn": {"id": self.id, "status": status, "error": error.map(|m| json!({"message": m}))}}))
        }
        /// Renames the thread, which has no other effect: once the name shows, every frame sent before it was handled.
        fn marks(&self, name: &str) -> Value { self.frame("thread/name/updated", json!({"threadName": name})) }
    }
    fn command(id: &str) -> Value { json!({"item": {"type": "commandExecution", "id": id, "command": "sleep 9"}}) }

    /// The scripted CLIs and a manager that runs them, with a home and a workspace of their own.
    struct Cli { m: HarnessManager, dir: TempDir }
    impl Cli {
        fn new() -> Self {
            let (dir, cli) = (TempDir::new(), installed_cli());
            for name in ["bin", "home", "work"] { fs::create_dir(dir.path(name)).unwrap(); }
            for (_, name) in ALL { symlink(&cli, dir.path("bin").join(name)).unwrap(); }
            let c = Self { m: Self::manager(&dir), dir };
            for (name, nothing) in [("codex.models", json!({"data": []})), ("codex.skills", json!({"data": []})), ("claude.models", json!({}))] { c.answers(name, nothing); }
            c
        }
        /// Sets what a CLI replies when it is asked for `name`.
        fn answers(&self, name: &str, reply: Value) { self.dir.write(&format!("bin/{name}"), format!("{reply}\n")); }
        fn manager(dir: &TempDir) -> HarnessManager {
            HarnessManager::with_binaries(dir.path("bin/codex"), dir.path("bin/claude"), dir.path("bin/agy"))
                .with_workspace_home(dir.path("home"))
        }

        async fn thread(&self, provider: Provider) -> String { self.thread_with(ProviderSettings::default_for(provider)).await }
        async fn thread_with(&self, settings: ProviderSettings) -> String {
            let work = self.dir.path("work").display().to_string();
            self.m.create_thread(settings.provider(), Some(work), None, Some(settings), None, &uid()).await.unwrap().thread_id
        }
        async fn turn(&self, thread: &str, prompt: &str) -> Turn {
            let sent = self.m.send_turn(thread, prompt, None, &uid()).await.unwrap();
            Turn { thread: sent.thread_id, id: sent.turn_id }
        }
        /// Runs a turn to its end, with other settings if given.
        async fn says(&self, thread: &str, prompt: &str, settings: Option<ProviderSettings>) -> ThreadSnapshot {
            self.m.send_turn(thread, prompt, settings, &uid()).await.unwrap();
            self.ended(thread).await
        }
        /// A running Codex turn whose app-server repeats what it is given, also for its other threads.
        async fn held(&self, thread: &str) -> (Turn, Held) {
            let turn = self.turn(thread, "[hold]").await;
            let held = self.hold(&turn.id).await;
            (turn, held)
        }
        async fn hold(&self, fifo: &str) -> Held { Held::open(self.dir.path("bin").join(fifo)).await }

        fn snapshot(&self, thread: &str) -> ThreadSnapshot { self.m.get_snapshot(thread).unwrap() }
        async fn until(&self, thread: &str, what: &str, ready: impl Fn(&ThreadSnapshot) -> bool) -> ThreadSnapshot {
            eventually(what, || Some(self.snapshot(thread)).filter(&ready)).await
        }
        /// Waits until no turn is running.
        async fn ended(&self, thread: &str) -> ThreadSnapshot { self.until(thread, "the turn to end", |s| s.thread.active_turn_id.is_none()).await }
        /// Waits for [`Turn::marks`].
        async fn marked(&self, thread: &str, name: &str) -> ThreadSnapshot { self.until(thread, name, |s| s.thread.title == name).await }

        fn events(&self, thread: &str) -> Vec<HarnessEvent> {
            match self.m.replay_since(thread, None, 0) {
                ReplayResult::Events(events) => events,
                other => panic!("{thread}: {other:?}"),
            }
        }
        /// When [`Turn::marks`] was handled.
        fn marked_at(&self, thread: &str, name: &str) -> DateTime<Utc> {
            let named = |e: &&HarnessEvent| matches!(&e.payload, HarnessEventPayload::ThreadUpdated { thread } if thread.title == name);
            self.events(thread).iter().find(named).map(at).unwrap()
        }
        /// The turn, status and error of every completion the thread was told of.
        fn completions(&self, thread: &str) -> Vec<(String, String, Option<String>)> {
            self.events(thread).into_iter().filter_map(|e| match e.payload {
                HarnessEventPayload::TurnCompleted { turn_id, status, error } => Some((turn_id, status, error)),
                _ => None,
            }).collect()
        }

        /// Processes started for threads, oldest first, each with its arguments.
        fn launches(&self, cli: &str) -> Vec<(i32, String)> {
            self.log(cli, "launches").into_iter().map(|(pid, args)| (pid, format!(" {args} "))).collect()
        }
        fn pids(&self, cli: &str) -> Vec<i32> { self.launches(cli).into_iter().map(|(pid, _)| pid).collect() }
        /// What the CLI's processes read, in order.
        fn wire(&self, cli: &str) -> Vec<(i32, Value)> {
            self.log(cli, "wire").into_iter().filter_map(|(pid, line)| Some((pid, serde_json::from_str(&line).ok()?))).collect()
        }
        fn log(&self, cli: &str, kind: &str) -> Vec<(i32, String)> {
            self.dir.read(&format!("bin/{cli}.{kind}")).lines()
                .filter_map(|l| l.split_once(' ')).map(|(pid, rest)| (pid.parse().unwrap(), rest.to_owned())).collect()
        }
        /// The parameters of every Codex request for `method`, with the app-server that got it.
        fn requests(&self, method: &str) -> Vec<(i32, Value)> {
            self.wire("codex").into_iter().filter(|(_, v)| v["method"] == method).map(|(pid, mut v)| (pid, v["params"].take())).collect()
        }
        /// Signs Codex in as `account`. `token` stands for everything a token refresh rewrites.
        fn log_in(&self, account: &str, token: &str) {
            let auth = json!({"tokens": {"account_id": account, "access_token": token, "refresh_token": token}, "last_refresh": token});
            self.dir.write("home/.codex/auth.json", auth.to_string());
        }
    }

    fn at(event: &HarnessEvent) -> DateTime<Utc> { DateTime::parse_from_rfc3339(&event.timestamp).unwrap().to_utc() }
    fn between(from: DateTime<Utc>, to: DateTime<Utc>) -> Duration { (to - from).to_std().unwrap_or_default() }
    fn is_completion(event: &HarnessEvent) -> bool { matches!(event.payload, HarnessEventPayload::TurnCompleted { .. }) }
    fn in_progress(item: &ChatItem) -> bool { matches!(item.status.as_deref(), Some("inProgress" | "in_progress")) }
    fn item_status<'a>(snap: &'a ThreadSnapshot, id: &str) -> Option<&'a str> { snap.items.iter().find(|i| i.id == id)?.status.as_deref() }
    /// Every prompt and answer, in order.
    fn said(snap: &ThreadSnapshot) -> Vec<&str> {
        snap.items.iter().filter(|i| i.kind == ChatItemKind::Message).map(|i| i.text.as_str()).collect()
    }
    fn flag<'a>(args: &'a str, name: &str) -> Option<&'a str> { args.split(' ').find_map(|a| a.strip_prefix(name)) }

    fn settings(provider: Provider, model: Option<&str>, effort: Option<&str>) -> ProviderSettings {
        let (model, effort) = (model.map(str::to_owned), effort.map(str::to_owned));
        match provider {
            Provider::Codex => ProviderSettings::Codex(CodexSettings { model, effort, ..Default::default() }),
            Provider::Claude => ProviderSettings::Claude(ClaudeSettings { model, effort, ..Default::default() }),
            Provider::Antigravity => ProviderSettings::Antigravity(AntigravitySettings { model, effort, ..Default::default() }),
        }
    }
    /// The same settings, paid for by an API credit account.
    fn billed(settings: ProviderSettings, account: &str) -> ProviderSettings {
        let api_credit_account_id = Some(account.to_owned());
        match settings {
            ProviderSettings::Codex(s) => ProviderSettings::Codex(CodexSettings { api_credit_account_id, ..s }),
            ProviderSettings::Claude(s) => ProviderSettings::Claude(ClaudeSettings { api_credit_account_id, ..s }),
            ProviderSettings::Antigravity(s) => ProviderSettings::Antigravity(AntigravitySettings { api_credit_account_id, ..s }),
        }
    }

    // ---- 1. Codex turns whose completion never comes ----

    type Frames = fn(&Turn) -> Vec<Value>;

    #[tokio::test]
    async fn codex_turns_end_exactly_once_when_their_completion_never_comes() {
        const SYSTEM: Option<&str> = Some("codex_system_error");
        const LIMIT: Option<&str> = Some("codex_error: usage limit");
        let cases: [(&str, Frames, &str, Option<&str>); 21] = [
            ("system error", |t| vec![t.begins("c"), t.stops("systemError")], "failed", SYSTEM),
            ("system error as a bare string", |t| vec![t.answers(), t.status(json!("systemError"))], "failed", SYSTEM),
            ("system error while retrying", |t| vec![t.begins("c"), t.error("reconnecting", true), t.stops("systemError")], "failed", SYSTEM),
            ("bare system error while retrying, in snake case", |t| vec![
                t.own("error", json!({"will_retry": true, "message": "reconnecting"})), t.status(json!("systemError")),
            ], "failed", SYSTEM),
            ("system error after a fatal one", |t| vec![t.error("usage limit", false), t.stops("systemError")], "failed", LIMIT),
            ("idle after the answer", |t| vec![t.begins("c"), t.ends("c"), t.answers(), t.stops("idle")], "completed", None),
            ("bare idle after the answer", |t| vec![t.answers(), t.status(json!("idle"))], "completed", None),
            ("idle with a command running", |t| vec![t.begins("c"), t.stops("idle")], "interrupted", None),
            ("idle with an answer, but a command running", |t| vec![t.begins("c"), t.answers(), t.stops("idle")], "interrupted", None),
            ("idle with half an answer", |t| vec![t.output("item/agentMessage/delta", "a"), t.stops("idle")], "interrupted", None),
            ("idle with work after the last answer", |t| vec![t.answers(), t.ends("c"), t.stops("idle")], "interrupted", None),
            ("idle with only the prompt", |t| vec![
                t.own("item/completed", json!({"item": {"type": "userMessage", "id": "u", "content": [{"type": "text", "text": "go"}]}})),
                t.stops("idle"),
            ], "interrupted", None),
            ("idle without any item", |t| vec![t.stops("idle")], "interrupted", None),
            ("idle while retrying", |t| vec![t.error("reconnecting", true), t.stops("idle")], "interrupted", None),
            ("unloaded", |t| vec![t.begins("c"), t.stops("notLoaded")], "interrupted", None),
            ("bare unloaded", |t| vec![t.status(json!("notLoaded"))], "interrupted", None),
            ("fatal error", |t| vec![t.begins("c"), t.error("usage limit", false)], "failed", LIMIT),
            ("fatal error without willRetry", |t| vec![t.own("error", json!({"error": {"message": "usage limit"}}))], "failed", LIMIT),
            ("fatal error that names no turn", |t| vec![t.frame("error", json!({"error": "usage limit"}))], "failed", LIMIT),
            ("fatal error after the answer", |t| vec![t.answers(), t.error("usage limit", false)], "failed", LIMIT),
            ("fatal error, then idle", |t| vec![t.answers(), t.error("usage limit", false), t.stops("idle")], "failed", LIMIT),
        ];
        // All on one app-server, so that a settlement that reached another thread would show as well.
        let c = Cli::new();
        let mut turns = Vec::new();
        for _ in &cases { turns.push(c.turn(&c.thread(Provider::Codex).await, "[open]").await); }
        let (carrier, mut server) = c.held(&c.thread(Provider::Codex).await).await;
        let sent = Utc::now();
        for (turn, (_, frames, ..)) in turns.iter().zip(&cases) {
            // Work that no turn claims, as Codex reports it when it leaves out the turn id.
            server.send([turn.frame("item/started", command("orphan"))]).await;
            server.send(frames(turn)).await;
        }
        let mut settled = Vec::new();
        for (turn, (name, _, status, error)) in turns.iter().zip(&cases) {
            let snap = c.ended(&turn.thread).await;
            assert_eq!(c.completions(&turn.thread), [(turn.id.clone(), status.to_string(), error.map(str::to_owned))], "{name}");
            let shown = if *status == "failed" { ThreadRunStatus::Error } else { ThreadRunStatus::Idle };
            assert_eq!((snap.thread.status, snap.thread.last_error.as_deref()), (shown, *error), "{name}");
            assert!(!snap.items.iter().any(in_progress), "{name}: {:?}", snap.items);
            assert_eq!(item_status(&snap, "orphan"), Some(*status), "{name}: unclaimed work ends with the turn");
            let done = c.events(&turn.thread).iter().find(|e| is_completion(e)).map(at).unwrap();
            assert!(between(sent, done) >= GRACE - Duration::from_millis(10), "{name}: settled without waiting for the completion");
            settled.push(snap);
        }

        // The completion shows up after all, and says something else.
        for (turn, (_, _, status, _)) in turns.iter().zip(&cases) {
            let other = if *status == "failed" { turn.completes("completed", None) } else { turn.completes("failed", Some("late")) };
            server.send([other.clone(), other, turn.marks("late completion handled")]).await;
        }
        for ((turn, before), (name, ..)) in turns.iter().zip(settled).zip(&cases) {
            let mut after = c.marked(&turn.thread, "late completion handled").await;
            assert_eq!(c.completions(&turn.thread).len(), 1, "{name}");
            assert_eq!(after.seq, before.seq + 1, "{name}: only the marker left a trace");
            (after.seq, after.thread.last_seq) = (before.seq, before.thread.last_seq);
            (after.thread.title, after.thread.updated_at) = (before.thread.title.clone(), before.thread.updated_at.clone());
            assert_eq!(after, before, "{name}");
        }

        // The app-server and its threads are still good.
        server.send([carrier.completes("completed", None)]).await;
        drop(server);
        for turn in &turns[..3] { assert_eq!(c.says(&turn.thread, "again", None).await.thread.status, ThreadRunStatus::Idle); }
        assert_eq!(c.pids("codex").len(), 1);
        c.m.shutdown().await;
    }

    #[tokio::test]
    async fn a_turn_the_user_stopped_is_interrupted_whatever_codex_says_next() {
        let c = Cli::new();
        let mut turns = Vec::new();
        for _ in 0..3 { turns.push(c.turn(&c.thread(Provider::Codex).await, "[open]").await); }
        for turn in &turns {
            c.m.interrupt_turn(&turn.thread, Some(&turn.id), &uid()).await.unwrap();
            assert_eq!(c.snapshot(&turn.thread).thread.status, ThreadRunStatus::Stopping);
        }
        let (_, mut server) = c.held(&c.thread(Provider::Codex).await).await;
        server.send([turns[0].stops("systemError"), turns[1].error("aborted", false), turns[2].answers(), turns[2].stops("idle")]).await;
        for turn in &turns {
            let snap = c.ended(&turn.thread).await;
            assert_eq!((snap.thread.status, snap.thread.last_error), (ThreadRunStatus::Idle, None));
            assert_eq!(c.completions(&turn.thread), [(turn.id.clone(), "interrupted".into(), None)]);
        }
        c.m.shutdown().await;
    }

    #[tokio::test]
    async fn settling_withdraws_the_approvals_the_turn_was_waiting_for() {
        let c = Cli::new();
        let id = c.thread(Provider::Codex).await;
        let (turn, mut server) = c.held(&id).await;
        let ask = |key: &str, method: &str| {
            let mut request = turn.own(method, json!({"itemId": key, "command": "rm -rf build"}));
            request["id"] = json!(key);
            request
        };
        server.send([ask("ask-1", "item/commandExecution/requestApproval"), ask("ask-2", "item/fileChange/requestApproval")]).await;
        let waiting = c.until(&id, "both approvals", |s| s.pending_approvals.len() == 2).await;
        assert_eq!(waiting.thread.status, ThreadRunStatus::NeedsApproval);

        server.send([turn.stops("systemError")]).await;
        let snap = c.ended(&id).await;
        assert_eq!((snap.pending_approvals.len(), snap.thread.pending_approval_count), (0, 0));
        assert_eq!((snap.thread.status, snap.thread.last_error.as_deref()), (ThreadRunStatus::Error, Some("codex_system_error")));
        let outcome: Vec<String> = c.events(&id).into_iter().skip_while(|e| e.seq <= waiting.seq).filter_map(|e| match e.payload {
            HarnessEventPayload::ApprovalResolved { decision, .. } => Some(decision),
            HarnessEventPayload::TurnCompleted { status, .. } => Some(status),
            _ => None,
        }).collect();
        assert_eq!(outcome, ["cancel", "cancel", "failed"]);

        // A tap on the stale card does nothing, here or in Codex.
        for approval in &waiting.pending_approvals {
            let accept = ApprovalResolution { decision: "accept".into(), answers: None, updated_input: None, revision: Some(approval.revision) };
            assert_eq!(c.m.resolve_approval(&approval.approval_id, accept).unwrap_err(), "approval_not_pending");
        }
        drop(server);
        c.says(&id, "again", None).await;
        assert!(c.wire("codex").iter().all(|(_, v)| v["method"].is_string()), "an answer reached the app-server");
        c.m.shutdown().await;
    }

    #[tokio::test]
    async fn output_after_the_stop_moves_the_deadline_without_calling_it_off() {
        conclusive(async || {
            let c = Cli::new();
            let (turn, mut server) = c.held(&c.thread(Provider::Codex).await).await;
            server.send([turn.begins("c"), turn.marks("stopping"), turn.stops("idle")]).await;
            for n in 0..15 {
                tokio::time::sleep(GRACE / 5).await;
                server.send([match n % 5 {
                    0 => turn.output("item/commandExecution/outputDelta", "c"),
                    1 => turn.output("item/agentMessage/delta", "a"),
                    2 => turn.output("item/reasoning/textDelta", "r"),
                    3 => turn.output("item/reasoning/summaryTextDelta", "r"),
                    _ => turn.begins(&format!("c{n}")),
                }]).await;
            }
            server.send([turn.marks("quiet")]).await;
            c.marked(&turn.thread, "quiet").await;
            c.ended(&turn.thread).await;
            let events = c.events(&turn.thread);
            let from = c.marked_at(&turn.thread, "stopping");
            let output: Vec<_> = events.iter().filter(|e| !is_completion(e)).map(at).filter(|t| *t >= from).collect();
            // A pause longer than the grace period rightly ends the turn, so only steady output says anything.
            let steady = output.windows(2).all(|w| between(w[0], w[1]) < GRACE * 3 / 4);
            if steady {
                let last = events.iter().rfind(|e| !is_completion(e) && !matches!(e.payload, HarnessEventPayload::ThreadUpdated { .. })).map(at).unwrap();
                let done = events.iter().find(|e| is_completion(e)).map(at).unwrap();
                assert!(between(from, last) > GRACE * 2, "output went on well past the first deadline");
                assert!(between(last, done) >= GRACE - Duration::from_millis(10), "the deadline counts from the last output");
                assert_eq!(c.completions(&turn.thread), [(turn.id, "interrupted".into(), None)]);
            }
            c.m.shutdown().await;
            steady
        }).await;
    }

    #[tokio::test]
    async fn a_turn_that_goes_on_after_all_is_not_settled() {
        let cases: [(&str, Frames); 6] = [
            ("idle, then active", |t| vec![t.stops("idle"), t.stops("active")]),
            ("system error, then bare active", |t| vec![t.stops("systemError"), t.status(json!("active"))]),
            ("system error, then a retry", |t| vec![t.stops("systemError"), t.error("reconnecting", true)]),
            ("unloaded, then started over", |t| vec![t.stops("notLoaded"), t.starts()]),
            ("fatal error, then output", |t| vec![t.error("a tool failed", false), t.output("item/agentMessage/delta", "a")]),
            ("fatal error of some other turn", |t| vec![t.frame("error", json!({"turnId": "elsewhere", "error": "usage limit"}))]),
        ];
        conclusive(async || {
            let c = Cli::new();
            let mut turns = Vec::new();
            for _ in &cases { turns.push(c.turn(&c.thread(Provider::Codex).await, "[open]").await); }
            let (_, mut server) = c.held(&c.thread(Provider::Codex).await).await;
            for (turn, (_, frames)) in turns.iter().zip(&cases) {
                server.send([vec![turn.marks("before")], frames(turn), vec![turn.marks("after")]].concat()).await;
            }
            let mut prompt = true;
            for turn in &turns {
                c.marked(&turn.thread, "after").await;
                prompt &= between(c.marked_at(&turn.thread, "before"), c.marked_at(&turn.thread, "after")) < GRACE * 3 / 4;
            }
            if prompt {
                tokio::time::sleep(GRACE * 5 / 2).await;
                server.send(turns.iter().map(|t| t.marks("later"))).await;
                for (turn, (name, _)) in turns.iter().zip(&cases) {
                    let snap = c.marked(&turn.thread, "later").await;
                    assert_eq!((snap.thread.active_turn_id.as_ref(), snap.thread.status), (Some(&turn.id), ThreadRunStatus::Running), "{name}");
                    assert!(c.completions(&turn.thread).is_empty(), "{name}");
                }
                // Its own completion still ends it, once.
                server.send(turns.iter().map(|t| t.completes("completed", None))).await;
                for (turn, (name, _)) in turns.iter().zip(&cases) {
                    c.ended(&turn.thread).await;
                    assert_eq!(c.completions(&turn.thread), [(turn.id.clone(), "completed".into(), None)], "{name}");
                }
            }
            c.m.shutdown().await;
            prompt
        }).await;
    }

    #[tokio::test]
    async fn a_reason_that_follows_the_system_error_is_the_one_reported() {
        conclusive(async || {
            let c = Cli::new();
            let (turn, mut server) = c.held(&c.thread(Provider::Codex).await).await;
            server.send([turn.marks("before"), turn.stops("systemError"), turn.error("usage limit", false), turn.marks("after")]).await;
            c.marked(&turn.thread, "after").await;
            let prompt = between(c.marked_at(&turn.thread, "before"), c.marked_at(&turn.thread, "after")) < GRACE * 3 / 4;
            c.ended(&turn.thread).await;
            if prompt { assert_eq!(c.completions(&turn.thread), [(turn.id, "failed".into(), Some("codex_error: usage limit".into()))]); }
            c.m.shutdown().await;
            prompt
        }).await;
    }

    #[tokio::test]
    async fn a_late_completion_of_an_older_turn_leaves_the_new_turn_alone() {
        conclusive(async || {
            let c = Cli::new();
            let id = c.thread(Provider::Codex).await;
            let (old, mut server) = c.held(&id).await;
            let new = Turn { thread: id.clone(), id: "turn-new".into() };
            server.send([old.begins("old"), old.marks("before"), old.stops("idle"), new.starts(), new.marks("after")]).await;
            c.marked(&id, "after").await;
            let prompt = between(c.marked_at(&id, "before"), c.marked_at(&id, "after")) < GRACE * 3 / 4;
            if prompt {
                server.send([
                    new.begins("new"), new.frame("item/started", command("orphan")),
                    old.completes("failed", Some("late")), new.marks("superseded"),
                ]).await;
                c.marked(&id, "superseded").await;
                // The old turn's pending settlement must not end the new one either.
                tokio::time::sleep(GRACE * 2).await;
                let snap = c.snapshot(&id);
                assert_eq!((snap.thread.active_turn_id.as_deref(), snap.thread.status, snap.thread.last_error.as_deref()), (Some("turn-new"), ThreadRunStatus::Running, None));
                let states = |s: &ThreadSnapshot| ["old", "new", "orphan"].map(|i| item_status(s, i).unwrap().to_owned());
                assert_eq!(states(&snap), ["failed", "inProgress", "inProgress"], "unclaimed work belongs to the turn that runs now");

                server.send([new.stops("notLoaded")]).await;
                let snap = c.ended(&id).await;
                assert_eq!(states(&snap), ["failed", "interrupted", "interrupted"]);
                assert_eq!((snap.thread.status, snap.thread.last_error), (ThreadRunStatus::Idle, None));
                assert_eq!(c.completions(&id), [(old.id, "failed".into(), Some("late".into())), (new.id, "interrupted".into(), None)]);
            }
            c.m.shutdown().await;
            prompt
        }).await;
    }

    #[tokio::test]
    async fn a_retired_app_server_serves_its_turns_to_the_end_and_is_then_replaced() {
        let retire = async |trigger: &str| {
            let c = Cli::new();
            c.log_in("first", "1");
            let (a, b) = (c.thread(Provider::Codex).await, c.thread(Provider::Codex).await);
            c.log_in("first", "2");
            c.thread(Provider::Codex).await;
            let old = c.pids("codex")[0];
            assert_eq!(c.pids("codex"), [old], "{trigger}: refreshed tokens are the same login");
            let first = c.turn(&a, "[open]").await;
            let (second, mut server) = c.held(&b).await;
            server.send([second.begins("c")]).await;
            match trigger {
                "retire_provider_pipes" => c.m.retire_provider_pipes(Provider::Codex).await,
                "reset_codex_runtime" => c.m.reset_codex_runtime().await,
                "reset_harness_provider_runtime" => crate::reset_harness_provider_runtime(&c.m, ProviderKind::Codex).await,
                _ => c.log_in("second", "3"),
            }

            // New work goes to a new process while the old one keeps serving both turns.
            c.thread(Provider::Codex).await;
            let new = c.pids("codex")[1];
            server.send([second.output("item/commandExecution/outputDelta", "c"), first.stops("systemError")]).await;
            let snap = c.ended(&a).await;
            assert_eq!(snap.thread.last_error.as_deref(), Some("codex_system_error"), "{trigger}");
            server.send([second.output("item/commandExecution/outputDelta", "c"), second.marks("still served")]).await;
            let snap = c.marked(&b, "still served").await;
            assert_eq!((snap.thread.active_turn_id.as_ref(), snap.items[0].text.as_str()), (Some(&second.id), ".."), "{trigger}");
            assert!(alive(old), "{trigger}: one turn ended, another still runs");

            // Nobody sends `turn/completed`, so only the grace period can let the process go.
            server.send([second.ends("c"), second.answers(), second.stops("idle")]).await;
            c.ended(&b).await;
            assert_eq!(c.completions(&b), [(second.id, "completed".into(), None)], "{trigger}");
            exits(old).await;

            for id in [&a, &b] {
                let kept = c.snapshot(id);
                let snap = c.says(id, "again", None).await;
                assert_eq!((&snap.thread.thread_id, &snap.thread.native_resume_id), (id, &kept.thread.native_resume_id), "{trigger}");
                assert!(snap.items.starts_with(&kept.items), "{trigger}: the transcript survives");
            }
            assert_eq!(c.pids("codex"), [old, new], "{trigger}");
            let resumed: Vec<_> = c.requests("thread/resume").into_iter().map(|(pid, p)| (pid, p["threadId"].as_str().unwrap().to_owned())).collect();
            assert_eq!(resumed, [(new, a), (new, b)], "{trigger}");
            c.m.shutdown().await;
        };
        tokio::join!(retire("retire_provider_pipes"), retire("reset_codex_runtime"), retire("reset_harness_provider_runtime"), retire("another login"));
    }

    // ---- 2. Switching accounts ----

    /// The CLIs that run once per thread, with the argument that continues a conversation.
    const RESUMING: [(Provider, ProviderKind, &str, &str); 2] = [
        (Provider::Claude, ProviderKind::Claude, "claude", "--resume="),
        (Provider::Antigravity, ProviderKind::Antigravity, "agy", "--conversation="),
    ];

    #[tokio::test]
    async fn switching_accounts_replaces_an_idle_cli_and_keeps_its_conversation() {
        for (provider, kind, cli, resume) in RESUMING {
            for reset in [false, true] {
                let c = Cli::new();
                let id = c.thread(provider).await;
                let before = c.says(&id, "first", None).await;
                let native = before.thread.native_resume_id.clone().unwrap();
                let old = c.pids(cli)[0];
                assert!(alive(old));
                if reset { crate::reset_harness_provider_runtime(&c.m, kind).await } else { c.m.retire_provider_pipes(provider).await }
                exits(old).await;
                // Switching again finds nothing left to close.
                c.m.retire_provider_pipes(provider).await;
                assert_eq!(c.snapshot(&id), before, "{cli}: only the process is gone");
                assert_eq!(c.m.list_threads(), std::slice::from_ref(&before.thread), "{cli}");

                let after = c.says(&id, "second", None).await;
                let launches = c.launches(cli);
                let (new, args) = &launches[1];
                assert!(launches.len() == 2 && *new != old && alive(*new), "{cli}: {launches:?}");
                assert_eq!((flag(&launches[0].1, resume), flag(args, resume)), (None, Some(native.as_str())), "{cli}");
                assert_eq!((&after.thread.thread_id, after.thread.native_resume_id.as_ref()), (&id, Some(&native)), "{cli}");
                assert!(after.items.starts_with(&before.items), "{cli}");
                assert_eq!(said(&after), ["first", "Answer 1", "second", "Answer 1"], "{cli}");
                c.m.shutdown().await;
            }
        }
    }

    #[tokio::test]
    async fn switching_accounts_before_the_first_prompt_loses_nothing() {
        for (provider, _, cli, _) in RESUMING {
            let c = Cli::new();
            let id = c.thread(provider).await;
            let old = eventually("the CLI to start", || c.pids(cli).first().copied()).await;
            // agy says which conversation it is right away, Claude only with its first answer.
            let before = c.until(&id, "the conversation", |s| s.thread.native_resume_id.is_some() || provider == Provider::Claude).await;
            c.m.retire_provider_pipes(provider).await;
            exits(old).await;
            assert_eq!(c.snapshot(&id), before, "{cli}");
            assert_eq!(said(&c.says(&id, "first", None).await), ["first", "Answer 1"], "{cli}");
            assert_eq!(c.pids(cli).len(), 2, "{cli}");
            c.m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn switching_accounts_lets_a_running_turn_finish_first() {
        for (provider, _, cli, resume) in RESUMING {
            const WHOLE: &str = "Half of the answer";
            let (starts, ends) = match provider {
                Provider::Claude => {
                    let piece = |text: &str| json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}});
                    let stream = |event: Value| json!({"type": "stream_event", "event": event});
                    (vec![stream(json!({"type": "message_start", "message": {"id": "m"}})), stream(piece("Half of "))], vec![
                        stream(piece("the answer")),
                        json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "text", "text": WHOLE}]}}),
                        json!({"type": "result", "subtype": "success", "is_error": false, "result": WHOLE}),
                    ])
                }
                _ => {
                    let piece = |text: &str| json!({"event": "step_update", "step_update": {"state": "ACTIVE", "step_index": 1, "step_type": "agent_response", "text_delta": text}});
                    (vec![piece("Half of ")], vec![piece("the answer"), json!({"event": "result", "result": {"status": "success", "response": WHOLE}})])
                }
            };
            for at_once in [false, true] {
                let c = Cli::new();
                let id = c.thread(provider).await;
                let native = c.says(&id, "first", None).await.thread.native_resume_id.unwrap();
                let turn = c.turn(&id, "[hold]").await;
                let old = c.pids(cli)[0];
                let mut server = c.hold(&format!("held-{old}-2")).await;
                server.send(starts.clone()).await;
                c.until(&id, "half of the answer", |s| said(s).last() == Some(&"Half of ")).await;

                c.m.retire_provider_pipes(provider).await;
                tokio::time::sleep(TRANSCRIPT * 3).await;
                let running = c.snapshot(&id);
                assert!(alive(old), "{cli}: stopped in the middle of an answer");
                assert_eq!((running.thread.status, running.thread.active_turn_id.as_ref()), (ThreadRunStatus::Running, Some(&turn.id)), "{cli}");
                server.send(ends.clone()).await;
                let done = c.ended(&id).await;
                assert_eq!(said(&done), ["first", "Answer 1", "[hold]", WHOLE], "{cli}");
                assert_eq!(c.completions(&id).last(), Some(&(turn.id, "completed".into(), None)), "{cli}");
                if !at_once {
                    exits(old).await;
                    assert_eq!(c.snapshot(&id), done, "{cli}: only the process is gone");
                }

                // Also when the next prompt is sent before the old process had time to go.
                let after = c.says(&id, "again", None).await;
                exits(old).await;
                let launches = c.launches(cli);
                assert_eq!((launches.len(), flag(&launches[1].1, resume)), (2, Some(native.as_str())), "{cli}");
                assert_eq!((&after.thread.thread_id, after.thread.native_resume_id), (&id, Some(native)), "{cli}");
                assert!(after.items.starts_with(&done.items), "{cli}");
                assert_eq!(after.items[done.items.len()..].iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["again", "Answer 1"], "{cli}");
                c.m.shutdown().await;
            }
        }
    }

    #[tokio::test]
    async fn switching_accounts_keeps_threads_that_a_restart_interrupted() {
        let mut c = Cli::new();
        let stored = |(provider, cli): (Provider, &str)| {
            let item = |id: &str, role: &str, kind: &str, text: &str, status: &str| json!({
                "id": id, "turn_id": "t0", "role": role, "kind": kind, "text": text, "status": status,
                "plan_steps": [], "metadata": null, "timestamp": "2026-12-24T09:00:00Z",
            });
            json!({"epoch": "epoch-0", "seq": 3, "thread": {
                "thread_id": format!("stored-{cli}"), "native_resume_id": format!("native-{cli}"), "provider": provider, "title": "Kept",
                "cwd": c.dir.path("work"), "status": "running", "active_turn_id": "t0", "settings": ProviderSettings::default_for(provider),
                "pending_approval_count": 0, "epoch": "epoch-0", "last_seq": 3, "updated_at": "2026-12-24T09:00:00Z", "remote_shared": true,
            }, "items": [
                item("u", "user", "message", "Refactor it", "completed"), item("a", "assistant", "message", "Half of ", "in_progress"),
                item("c", "tool", "command", "cargo test", "in_progress"),
            ], "pending_approvals": [], "latest_plan": []})
        };
        let path = c.dir.write("threads.json", json!({"version": 1, "threads": ALL.map(stored)}).to_string());
        c.m = Cli::manager(&c.dir).with_persistence(&path);
        let ids = ALL.map(|(_, cli)| format!("stored-{cli}"));
        let before = ids.each_ref().map(|id| c.snapshot(id));
        for (snap, (_, cli)) in before.iter().zip(ALL) {
            assert_eq!((snap.thread.status, snap.thread.active_turn_id.as_ref()), (ThreadRunStatus::Idle, None), "{cli}");
            assert_eq!(snap.thread.interrupted_reason.as_deref(), Some("interrupted_by_restart"), "{cli}");
            assert_eq!((snap.thread.native_resume_id.clone(), said(snap)), (Some(format!("native-{cli}")), vec!["Refactor it", "Half of "]), "{cli}");
            assert!(!snap.items.iter().any(in_progress), "{cli}");
        }

        for (provider, kind) in [(Provider::Codex, ProviderKind::Codex), (Provider::Claude, ProviderKind::Claude), (Provider::Antigravity, ProviderKind::Antigravity)] {
            c.m.retire_provider_pipes(provider).await;
            crate::reset_harness_provider_runtime(&c.m, kind).await;
        }
        assert_eq!(ids.each_ref().map(|id| c.snapshot(id)), before);
        c.m.flush_persistence().await.unwrap();
        let reloaded = Cli::manager(&c.dir).with_persistence(&path);
        for (id, before) in ids.iter().zip(&before) {
            let after = reloaded.get_snapshot(id).unwrap();
            assert_eq!((&after.items, &after.thread.interrupted_reason), (&before.items, &before.thread.interrupted_reason), "{id} on disk");
            assert_eq!(after.thread.native_resume_id, before.thread.native_resume_id, "{id} on disk");
        }

        // Each picks up its own conversation again.
        for (id, before) in ids.iter().zip(&before) {
            let after = c.says(id, "Go on", None).await;
            assert!(after.items.starts_with(&before.items), "{id}");
            assert_eq!((after.thread.interrupted_reason, &after.thread.native_resume_id), (None, &before.thread.native_resume_id), "{id}");
        }
        for (_, _, cli, resume) in RESUMING { assert_eq!(flag(&c.launches(cli)[0].1, resume), Some(format!("native-{cli}").as_str())); }
        assert_eq!(c.requests("thread/resume")[0].1["threadId"], "native-codex");
        c.m.shutdown().await;
    }

    #[tokio::test]
    async fn switching_accounts_leaves_threads_on_api_credits_alone() {
        let Some(_) = sandbox("switching_accounts_leaves_threads_on_api_credits_alone") else { return };
        let c = Cli::new();
        c.m.set_claude_api_hooks(
            Arc::new(|_, account| Box::pin(async move {
                Ok(ClaudeApiLaunchEnv { api_key_or_token: format!("fixture-{account}"), account_id: account, base_url: None, tracked_by_proxy: true })
            })),
            Arc::new(|_, _, _, _, _| {}),
            Arc::new(|_| {}),
        );
        // Two threads on API credits, one by its settings and one by the route it was last billed to, and one on the login.
        let by_settings = c.thread_with(billed(settings(Provider::Claude, None, None), "pool")).await;
        let (by_route, on_login) = (c.thread(Provider::Claude).await, c.thread(Provider::Claude).await);
        for id in [&by_settings, &by_route, &on_login] { c.says(id, "first", None).await; }
        c.m.record_claude_api_route(&by_route, "pool".into(), "Pool".into(), 0);
        let launches = c.launches("claude");
        assert_eq!([0, 1, 2].map(|n| flag(&launches[n].1, "key=").unwrap()), ["fixture-pool", "-", "-"]);
        let [billed_pid, routed_pid, login_pid] = c.pids("claude")[..] else { panic!("{launches:?}") };
        let kept = [&by_settings, &by_route].map(|id| c.snapshot(id));

        // Codex and Antigravity use no CLI for API credits, so what must survive is the running request and its history.
        let (go_on, requests) = (Arc::new(Notify::new()), Arc::new(Mutex::new(Vec::new())));
        let (wait, log) = (go_on.clone(), requests.clone());
        c.m.set_native_api_runner(Arc::new(move |request, chunks| {
            log.lock().unwrap().push(request.payload.to_string());
            let wait = wait.clone();
            Box::pin(async move {
                let _ = chunks.send(NativeApiStreamChunk::TextDelta("Half of ".into()));
                wait.notified().await;
                let _ = chunks.send(NativeApiStreamChunk::TextDelta("the answer".into()));
                let text = "Half of the answer";
                let raw_output = match request.provider {
                    Provider::Codex => json!([{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}]),
                    _ => json!({"role": "model", "parts": [{"text": text}]}),
                };
                Ok(NativeApiModelResponse {
                    account_id: request.selector, account_label: "Pool".into(), model: "fixture".into(), failovers: 0, raw_output,
                    tool_calls: Vec::new(), assistant_text: text.into(), input_tokens: 1, output_tokens: 1, cached_input_tokens: 0, reasoning_tokens: 0,
                })
            })
        }));
        let mut native = Vec::new();
        for provider in [Provider::Codex, Provider::Antigravity] {
            let id = c.thread_with(billed(settings(provider, None, None), "pool")).await;
            c.turn(&id, "first").await;
            c.until(&id, "half of the answer", |s| said(s).last() == Some(&"Half of ")).await;
            native.push(id);
        }

        for (provider, _) in ALL { c.m.retire_provider_pipes(provider).await; }
        c.m.reset_codex_runtime().await;
        exits(login_pid).await;
        tokio::time::sleep(TRANSCRIPT * 3).await;
        assert!(alive(billed_pid) && alive(routed_pid));
        assert_eq!([&by_settings, &by_route].map(|id| c.snapshot(id)), kept);
        for id in [&by_settings, &by_route] { assert_eq!(said(&c.says(id, "second", None).await), ["first", "Answer 1", "second", "Answer 2"]); }
        // Nor does the end of that turn count as the moment to go.
        tokio::time::sleep(TRANSCRIPT * 3).await;
        assert!(alive(billed_pid) && alive(routed_pid));
        assert_eq!(c.pids("claude"), [billed_pid, routed_pid, login_pid]);

        for id in &native {
            assert!(c.snapshot(id).thread.active_turn_id.is_some());
            go_on.notify_one();
        }
        for id in &native {
            let snap = c.ended(id).await;
            assert_eq!((said(&snap), snap.thread.last_error.as_deref()), (vec!["first", "Half of the answer"], None));
            assert_eq!(snap.thread.api_credit_route.unwrap().account_id, "pool");
            requests.lock().unwrap().clear();
            go_on.notify_one();
            c.says(id, "second", None).await;
            let request = requests.lock().unwrap().concat();
            assert!(["first", "Half of the answer", "second"].iter().all(|text| request.contains(text)), "{request}");
        }
        assert!(c.pids("codex").is_empty() && c.pids("agy").is_empty());
        c.m.shutdown().await;
    }

    #[tokio::test]
    async fn switching_accounts_of_one_provider_leaves_the_others_running() {
        for (provider, cli) in ALL {
            let c = Cli::new();
            let mut threads = Vec::new();
            for (provider, cli) in ALL {
                let id = c.thread(provider).await;
                c.says(&id, "first", None).await;
                threads.push((id, cli, c.pids(cli)[0]));
            }
            c.m.retire_provider_pipes(provider).await;
            for (id, name, pid) in &threads {
                if *name == cli { exits(*pid).await; continue; }
                tokio::time::sleep(TRANSCRIPT * 3).await;
                assert!(alive(*pid), "{cli} took {name} along");
                c.says(id, "second", None).await;
                assert_eq!(c.pids(name), [*pid], "{cli} took {name} along");
            }
            c.m.shutdown().await;
        }
    }

    // ---- 3. Efforts a model does not take ----

    #[tokio::test]
    async fn codex_gets_the_strongest_effort_its_model_takes_and_the_choice_is_kept() {
        let c = Cli::new();
        let offers = |id: &str, efforts: &[&str]| json!({
            "id": id, "model": id, "displayName": id, "defaultReasoningEffort": efforts.first(),
            "supportedReasoningEfforts": efforts.iter().map(|e| json!({"reasoningEffort": e})).collect::<Vec<_>>(),
        });
        c.answers("codex.models", json!({"data": [
            offers("gpt-6-sol", &["low", "medium", "high", "xhigh", "max"]), offers("gpt-6.3-astra", &["low", "medium", "high", "xhigh"]),
            offers("gpt-6-high", &["high"]), offers("gpt-6-luna", &["minimal", "low", "medium", "high"]), offers("gpt-4.1", &[]),
        ]}));
        c.m.probe_capabilities().await;
        let steps = [
            ("gpt-6-sol", Some("max")), ("gpt-6-high", Some("high")), ("gpt-6-sol", Some("max")), ("gpt-6-luna", Some("high")),
            ("gpt-6.3-astra", Some("xhigh")), ("gpt-4.1", None), ("gpt-6.3-astra", Some("xhigh")), ("gpt-4.1", None), ("gpt-6-sol", Some("max")),
        ];
        let on = |model: &str| settings(Provider::Codex, Some(model), Some("max"));
        let sent = |method: &str, effort: fn(&Value) -> Option<&Value>| -> Vec<(String, Option<String>)> {
            c.requests(method).iter().filter(|(_, p)| p["ephemeral"] != true)
                .map(|(_, p)| (p["model"].as_str().unwrap().to_owned(), effort(p).map(|e| e.as_str().unwrap().to_owned()))).collect()
        };
        let expected = steps.map(|(model, effort)| (model.to_owned(), effort.map(str::to_owned)));

        let id = c.thread_with(on("gpt-6-sol")).await;
        for (n, (model, _)) in steps.iter().enumerate() {
            // Chosen together with a prompt, or on its own before one.
            let with_prompt = (n % 2 == 0).then(|| on(model));
            if with_prompt.is_none() { c.m.update_settings(&id, on(model)).await.unwrap(); }
            let snap = c.says(&id, "go", with_prompt).await;
            assert_eq!((snap.thread.settings, snap.thread.last_error), (on(model), None), "{model}: the choice is kept");
        }
        assert_eq!(sent("turn/start", |p| p.get("effort")), expected);

        // The same when a thread is opened, here and on the next app-server.
        let in_config: fn(&Value) -> Option<&Value> = |p| p["config"].get("model_reasoning_effort");
        let mut threads = Vec::new();
        for (model, _) in steps { threads.push(c.thread_with(on(model)).await); }
        assert_eq!(sent("thread/start", in_config)[1..], expected);
        // Codex can only resume a thread once a turn has created its rollout.
        for (id, (model, _)) in threads.iter().zip(steps) {
            let snap = c.says(id, "first", None).await;
            assert_eq!((snap.thread.settings, snap.thread.last_error), (on(model), None));
        }
        let unstarted = c.thread_with(on(steps[1].0)).await;
        c.m.reset_codex_runtime().await;
        for (id, (model, _)) in threads.iter().zip(steps) { assert_eq!(c.says(id, "go", None).await.thread.settings, on(model)); }
        let first = c.says(&unstarted, "go", None).await.thread;
        assert_eq!((first.settings, first.last_error), (on(steps[1].0), None));
        let fresh = first.native_resume_id.unwrap();
        assert_ne!(fresh, unstarted);
        assert_eq!(c.requests("turn/start").last().unwrap().1["threadId"], fresh);
        assert_eq!(sent("thread/start", in_config)[1 + steps.len()..], [expected[1].clone(), expected[1].clone()]);
        assert_eq!(sent("turn/start", |p| p.get("effort")).last(), Some(&expected[1]));
        assert_eq!(sent("thread/resume", in_config), expected);

        // Going back to the model's own effort works for one that has none.
        let plain = settings(Provider::Codex, Some("gpt-4.1"), None);
        let snap = c.says(&threads[5], "go", Some(plain.clone())).await;
        assert_eq!((snap.thread.settings, snap.thread.status, snap.thread.last_error), (plain, ThreadRunStatus::Idle, None));
        assert_eq!(sent("turn/start", |p| p.get("effort")).last(), Some(&("gpt-4.1".into(), None)));
        c.m.shutdown().await;
    }

    #[tokio::test]
    async fn claude_gets_the_strongest_effort_its_model_takes_and_the_choice_is_kept() {
        let offers = |id: &str, efforts: &[&str]| json!({"value": id, "displayName": id, "isDefault": id == "claude-opus-5-6", "supportedEffortLevels": efforts});
        let models = json!({"models": [
            offers("claude-opus-5-6", &["low", "medium", "high", "xhigh", "max"]), offers("claude-sonnet-5-6", &["low", "medium", "high"]), offers("haiku", &[]),
        ]});
        let steps = [
            ("claude-opus-5-6", Some("max")), ("claude-sonnet-5-6", Some("high")), ("claude-opus-5-6[1m]", Some("max")),
            ("haiku", None), ("claude-sonnet-5-6", Some("high")), ("claude-opus-5-6", Some("max")),
        ];
        let on = |model: &str| settings(Provider::Claude, Some(model), Some("max"));
        for relaunch in [false, true] {
            let c = Cli::new();
            c.answers("claude.models", models.clone());
            c.m.probe_capabilities().await;
            let id = c.thread_with(on(steps[0].0)).await;
            for (model, _) in steps {
                if relaunch {
                    let old = *c.pids("claude").last().unwrap();
                    c.m.retire_provider_pipes(Provider::Claude).await;
                    exits(old).await;
                }
                assert_eq!(c.says(&id, "go", Some(on(model))).await.thread.settings, on(model), "{model}: the choice is kept");
            }
            // What was in force for each prompt: the arguments of its process, as changed since.
            let mut now: HashMap<i32, [Option<String>; 2]> = c.launches("claude").into_iter()
                .map(|(pid, args)| (pid, ["--model=", "--effort="].map(|f| flag(&args, f).map(str::to_owned)))).collect();
            let mut turns = Vec::new();
            for (pid, line) in c.wire("claude") {
                let (state, request) = (now.get_mut(&pid).unwrap(), &line["request"]);
                match request["subtype"].as_str() {
                    Some("set_model") => state[0] = request["model"].as_str().map(str::to_owned),
                    Some("apply_flag_settings") => if let Some(level) = request["settings"].get("effortLevel") { state[1] = level.as_str().map(str::to_owned) },
                    _ if line["type"] == "user" => turns.push(state.clone()),
                    _ => {}
                }
            }
            assert_eq!(turns, steps.map(|(model, effort)| [Some(model.to_owned()), effort.map(str::to_owned)]), "relaunched: {relaunch}");
            assert_eq!(c.pids("claude").len(), if relaunch { steps.len() + 1 } else { 1 });
            c.m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn opus_is_the_default_and_takes_every_effort_when_claude_lists_no_models() {
        let c = Cli::new();
        let capabilities = c.m.probe_capabilities().await;
        let claude = capabilities.iter().find(|p| p.provider == Provider::Claude).unwrap();
        let default: Vec<_> = claude.models.iter().filter(|m| m.is_default).collect();
        let [opus] = default[..] else { panic!("{default:?}") };
        assert_eq!((opus.id.as_str(), opus.supported_efforts.join(" ")), ("claude-opus-5-6", "low medium high xhigh max".to_owned()));
        for (model, effort, sent) in [
            (Some("claude-opus-5-6"), "max", "max"), (Some("claude-opus-5-6[1m]"), "max", "max"), (None, "max", "max"),
            (Some("claude-opus-5-6"), "ultra", "max"), (None, "persistent", "max"), (Some("claude-opus-5-6"), "minimal", "low"),
        ] {
            let chosen = settings(Provider::Claude, model, Some(effort));
            let id = c.thread_with(chosen.clone()).await;
            let (_, args) = c.launches("claude").pop().unwrap();
            assert_eq!((flag(&args, "--model="), flag(&args, "--effort=")), (model, Some(sent)), "{model:?} {effort}");
            assert_eq!(c.snapshot(&id).thread.settings, chosen);
        }
        c.m.shutdown().await;
    }

    #[tokio::test]
    async fn agy_gets_an_effort_only_for_models_that_do_not_name_one() {
        let c = Cli::new();
        let steps = [
            (Some("gemini-4-neon"), "max", Some("max")), (Some("gemini-4-neon-high"), "max", None), (Some("gemini-4-neon"), "max", Some("max")),
            (Some("gemini-4-neon"), "minimal", Some("low")), (Some("gemini-4-neon-xhigh"), "minimal", None), (Some("Gemini-4-Neon-XHIGH"), "max", None),
            (Some("gemini-4-high-neon"), "xhigh", Some("xhigh")), (Some("gemini-4-neon-minimal"), "max", None), (None, "minimal", Some("low")), (None, "max", Some("max")),
        ];
        let id = c.thread_with(settings(Provider::Antigravity, steps[0].0, Some(steps[0].1))).await;
        for (model, effort, _) in steps {
            let chosen = settings(Provider::Antigravity, model, Some(effort));
            assert_eq!(c.says(&id, "go", Some(chosen.clone())).await.thread.settings, chosen, "the choice is kept");
        }
        let native = c.snapshot(&id).thread.native_resume_id;
        let launches = c.launches("agy");
        assert_eq!(launches.len(), steps.len());
        for (n, ((_, args), (model, effort, sent))) in launches.iter().zip(steps).enumerate() {
            assert_eq!((flag(args, "--model="), flag(args, "--effort=")), (model, sent), "{model:?} {effort}");
            assert_eq!(flag(args, "--conversation="), native.as_deref().filter(|_| n > 0));
        }
        let before = c.snapshot(&id);
        assert_eq!(c.m.update_settings(&id, settings(Provider::Antigravity, None, Some("ultra"))).await.unwrap_err(), "invalid_settings");
        assert_eq!(c.snapshot(&id), before);
        c.m.shutdown().await;
    }

    /// An API credit account each for OpenAI and Google whose requests are answered here and kept with their address.
    struct Wallet { manager: Arc<ApiCreditsManager>, store: Arc<Store>, sent: Arc<Mutex<Vec<(String, Value)>>> }
    impl Wallet {
        /// Belongs in a [`sandbox`]: the store writes to the temporary directory.
        fn new() -> Self {
            let (mut data, mut keys) = (PersistedStore::default(), HashMap::new());
            let renewal = (chrono::Local::now().date_naive() + chrono::Duration::days(10)).to_string();
            for (id, provider, plan, model) in [
                ("openai", ProviderKind::Codex, "Pro 200", "gpt-6.3-astra"), ("google", ProviderKind::Antigravity, "Ultra 20x", "gemini-4-neon"),
            ] {
                data.accounts.push(serde_json::from_value(json!({
                    "id": id, "label": id, "provider": provider, "source": "manual", "plan": plan, "enabled": true,
                    "billing": {"next_renewal_date": renewal, "auto_renew": true},
                })).unwrap());
                data.api_credit_vaults.insert(id.into(), ApiCreditVaultMeta { has_key: true, verified_models: vec![model.into()], ..Default::default() });
                data.active_api_accounts.insert(provider, id.into());
                keys.insert(id.into(), format!("synthetic-{id}"));
            }
            let sent = Arc::new(Mutex::new(Vec::new()));
            let log = sent.clone();
            let manager = ApiCreditsManager::native_test_fixture(keys, move |request| {
                let url = request.url().to_string();
                let reply = if url.starts_with("https://api.openai.com/") {
                    json!({"type": "response.completed", "response": {"output": [
                        {"type": "reasoning", "id": "rs_1", "encrypted_content": "sealed", "summary": []},
                        {"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]},
                    ]}})
                } else {
                    json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "Done."}]}, "finishReason": "STOP"}]})
                };
                log.lock().unwrap().push((url, serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap()));
                axum::http::Response::new(format!("data: {reply}\r\n\r\n")).into()
            });
            Self { manager: Arc::new(manager), store: Arc::new(Store::test_fixture(data)), sent }
        }
        fn last(&self) -> (String, Value) { self.sent.lock().unwrap().last().unwrap().clone() }
        async fn openai(&self, model: &str, effort: Option<&str>, payload: &Value) -> Value {
            let (tx, _rx) = unbounded_channel();
            self.manager.execute_native_openai_responses_stream(&self.store, "openai", Some(model), effort, None, payload.clone(), tx).await.unwrap();
            self.last().1
        }
        async fn gemini(&self, model: &str, effort: Option<&str>, payload: &Value) -> Value {
            let (tx, _rx) = unbounded_channel();
            self.manager.execute_native_gemini_stream(&self.store, "google", Some(model), effort, payload.clone(), tx).await.unwrap();
            self.last().1
        }
    }

    #[tokio::test]
    async fn api_credit_requests_carry_only_the_reasoning_their_model_takes() {
        let Some(_) = sandbox("api_credit_requests_carry_only_the_reasoning_their_model_takes") else { return };
        let w = Wallet::new();
        const SEALED: &str = "reasoning.encrypted_content";
        const EFFORTS: [&str; 8] = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"];
        let input = json!([{"type": "reasoning", "id": "rs_0", "encrypted_content": "sealed"}, {"type": "message", "id": "msg_0", "role": "user", "content": "hi"}]);
        // As a client may send it: with what the model needs already there or not, and an effort chosen for another model.
        let payloads = [
            (json!({"input": input}), vec![]),
            (json!({"input": input, "include": [SEALED, "file_search_call.results"], "reasoning": {"effort": "max"}}), vec!["file_search_call.results"]),
        ];
        for (payload, included) in &payloads {
            for (models, strongest) in [
                (["gpt-6", "gpt-6-sol", "gpt-6.3-astra", "gpt-6.3-astra-2026-12-01", "gpt-5.2", "gpt-5.1-codex-max"], "xhigh"),
                (["gpt-5", "gpt-5.1", "gpt-5-mini", "codex-mini-latest", "o3", "o4-mini"], "high"),
            ] {
                for model in models {
                    for (effort, sent) in EFFORTS.into_iter().zip(["low", "low", "medium", "high", strongest, strongest, strongest, strongest]) {
                        let body = w.openai(model, Some(effort), payload).await;
                        assert_eq!((&body["model"], &body["reasoning"]["effort"]), (&json!(model), &json!(sent)), "{model} {effort}");
                        let include = body["include"].as_array().unwrap();
                        assert_eq!(include.iter().filter(|v| *v == SEALED).count(), 1, "{model}: {include:?}");
                        assert_eq!((include.len(), &body["input"]), (included.len() + 1, &input), "{model}");
                    }
                    assert_eq!(w.openai(model, None, payload).await.get("reasoning"), None, "{model}: no effort was chosen");
                }
            }
            for model in ["gpt-4.1", "gpt-4o", "gpt-5-chat-latest", "gpt-6-chat-latest"] {
                for effort in EFFORTS.into_iter().map(Some).chain([None]) {
                    let body = w.openai(model, effort, payload).await;
                    assert_eq!(body.get("reasoning"), None, "{model} {effort:?}");
                    assert_eq!(body.get("include"), (!included.is_empty()).then(|| json!(included)).as_ref(), "{model} {effort:?}");
                    assert_eq!(body["input"], json!([{"type": "message", "role": "user", "content": "hi"}]), "{model} {effort:?}");
                }
            }
        }

        let payload = json!({"contents": [], "generationConfig": {"temperature": 0, "thinkingConfig": {"thinkingLevel": "high"}}});
        for (model, budgets) in [
            ("gemini-4-neon", [512, 1024, 8192, 24576, 32768, 32768, 32768, 32768]), ("gemini-2.5-pro", [512, 1024, 8192, 24576, 32768, 32768, 32768, 32768]),
            ("gemini-3-flash", [512, 1024, 8192, 24576, 24576, 24576, 24576, 24576]),
        ] {
            for (effort, budget) in EFFORTS.into_iter().zip(budgets) {
                let body = w.gemini(model, Some(effort), &payload).await;
                assert_eq!(body["generationConfig"], json!({"temperature": 0, "thinkingConfig": {"includeThoughts": true, "thinkingBudget": budget}}), "{model} {effort}");
            }
        }
        for model in ["gemini-4-neon-image", "gemini-2.5-flash-preview-tts"] {
            assert_eq!(w.gemini(model, Some("max"), &payload).await["generationConfig"], json!({"temperature": 0}), "{model}");
        }
    }

    #[tokio::test]
    async fn an_api_credit_thread_keeps_its_effort_across_models_without_it() {
        let Some(_) = sandbox("an_api_credit_thread_keeps_its_effort_across_models_without_it") else { return };
        let (c, w) = (Cli::new(), Wallet::new());
        crate::wire_harness_api_hooks(&c.m, &w.manager, &w.store);
        let on = |model: &str| billed(settings(Provider::Codex, Some(model), Some("max")), "openai");
        let id = c.thread_with(on("gpt-6.3-astra")).await;
        for (model, effort) in [
            ("gpt-6.3-astra", Some("xhigh")), ("gpt-4.1", None), ("gpt-5.1", Some("high")), ("gpt-5-chat-latest", None), ("gpt-6-sol", Some("xhigh")),
        ] {
            let snap = c.says(&id, "go", Some(on(model))).await;
            assert_eq!((snap.thread.settings, snap.thread.last_error, snap.thread.api_credit_route.unwrap().account_id), (on(model), None, "openai".into()), "{model}");
            let (_, body) = w.last();
            assert_eq!((body["model"].as_str(), body["reasoning"]["effort"].as_str()), (Some(model), effort));
            let include = body.get("include").is_some_and(|i| i.to_string().contains("reasoning.encrypted_content"));
            let sealed = body["input"].as_array().unwrap().iter().any(|i| i["type"] == "reasoning");
            assert_eq!(include, effort.is_some(), "{model}: {body}");
            assert!(!sealed || effort.is_some(), "{model} cannot read sealed reasoning");
        }
        assert!(w.last().1["input"].to_string().contains("sealed"), "a model that can read it gets it again");

        let on = |model: &str| billed(settings(Provider::Antigravity, Some(model), Some("max")), "google");
        let id = c.thread_with(on("gemini-4-neon")).await;
        for (model, budget) in [("gemini-4-neon", Some(32768)), ("gemini-3-flash", Some(24576)), ("gemini-4-neon-image", None), ("gemini-4-neon", Some(32768))] {
            assert_eq!(c.says(&id, "go", Some(on(model))).await.thread.settings, on(model));
            let (url, body) = w.last();
            assert!(url.contains(&format!("/models/{model}:")), "{url}");
            assert_eq!(body["generationConfig"]["thinkingConfig"]["thinkingBudget"].as_u64(), budget, "{model}");
        }
        assert!(ALL.iter().all(|(_, cli)| c.pids(cli).is_empty()));
        c.m.shutdown().await;
    }

    // ---- 4. Skills in code, and private folders ----

    /// The skills Codex is given for each prompt.
    async fn skills_for(prompts: &[&str]) -> Vec<Vec<String>> {
        let c = Cli::new();
        let skills = ["deploy", "test", "release", "retired"]
            .map(|name| json!({"name": name, "description": name, "path": format!("/skills/{name}/SKILL.md"), "enabled": name != "retired"}));
        c.answers("codex.skills", json!({"data": [{"cwd": "/", "errors": [], "skills": skills}]}));
        let id = c.thread(Provider::Codex).await;
        for prompt in prompts { c.says(&id, prompt, None).await; }
        let turns = c.requests("turn/start");
        assert_eq!(turns.len(), prompts.len());
        let given = turns.iter().zip(prompts).map(|((_, turn), prompt)| {
            let (text, skills) = turn["input"].as_array().unwrap().split_first().unwrap();
            assert_eq!(*text, json!({"type": "text", "text": prompt}), "the prompt itself is never rewritten");
            skills.iter().map(|s| {
                let name = s["name"].as_str().unwrap();
                assert_eq!(*s, json!({"type": "skill", "name": name, "path": format!("/skills/{name}/SKILL.md")}));
                name.to_owned()
            }).collect()
        }).collect();
        c.m.shutdown().await;
        given
    }

    #[tokio::test]
    async fn shell_variables_in_fences_of_every_length_never_load_a_skill() {
        let mut prompts = Vec::new();
        for (mark, other) in [("`", "~"), ("~", "`")] {
            for len in 3..=20 {
                let (fence, shorter, info) = (mark.repeat(len), mark.repeat(len - 1), ["", "bash", " zsh title=x"][len % 3]);
                let (same, longer) = (other.repeat(len), other.repeat(len + 1));
                // Between the variables, everything that only looks like the end: a shorter run, the other mark, and a full run
                // with text or another mark after it.
                let block = format!("{fence}{info}\n$deploy --now\n{shorter}\n$test\n{same}\n$deploy\n{longer}\n$test\n{fence} $deploy\n$test\n{fence} {mark}\n$deploy\n\n$test");
                prompts.push((format!("Look:\n{block}"), false));
                for end in [fence.clone(), format!("   {fence}{mark}{mark}  ")] {
                    prompts.push((format!("Look:\n{block}\n{end}\nNow use $release."), true));
                }
            }
        }
        let texts: Vec<_> = prompts.iter().map(|(text, _)| text.as_str()).collect();
        for ((text, closed), given) in prompts.iter().zip(skills_for(&texts).await) {
            assert_eq!(given, if *closed { vec!["release"] } else { vec![] }, "{text}");
        }
    }

    #[tokio::test]
    async fn only_skills_named_in_prose_are_loaded() {
        let cases: [(&str, &[&str]); 36] = [
            // Fences in fences, info strings, Windows line ends, indentation and quotes.
            ("````markdown\n```bash\n$deploy\n```\n$test\n````", &[]),
            ("~~~~zsh\n$deploy\n~~~\n$test\n~~~~", &[]),
            ("~~~\n```bash\n$deploy\n```\n$test\n~~~", &[]),
            ("```\n~~~\n$deploy\n~~~\n$test\n```", &[]),
            ("```bash\r\n$deploy\r\n```\r\n", &[]),
            ("```bash\r\n$deploy\r\n```\r\nThen $test.", &["test"]),
            ("1. Run this:\n\n   ```bash\n   $deploy\n   ```\n\n2. Use $test.", &["test"]),
            ("> ```bash\n> $deploy\n> ```\n\n$test", &["test"]),
            ("```a\n$deploy\n```\n$test\n```b\n$deploy\n```", &["test"]),
            // Code within a line.
            ("`$deploy`", &[]),
            ("``$deploy``", &[]),
            ("```$test```", &[]),
            ("`` ` $deploy ` ``", &[]),
            ("```` ``` $deploy ``` ````", &[]),
            ("`$deploy\n$test`", &[]),
            ("`` $deploy ` $test ``", &[]),
            ("``$test`` is code, $deploy is not, `$release` is.", &["deploy"]),
            // Prose.
            ("$deploy", &["deploy"]),
            ("Run $deploy, then ($test). Then $deploy again!", &["deploy", "test"]),
            ("배포는 $deploy로 하고 `$test`는 빼줘", &["deploy"]),
            ("Ship it with $deploy: now", &["deploy"]),
            ("A stray ` here.\n\nUse $deploy.", &["deploy"]),
            ("A stray ` here.\n\nUse $deploy, not `$test`.", &["deploy"]),
            ("A stray `` and `` ` `` here.\n\nUse $deploy.", &["deploy"]),
            ("````\n```\n$test\n````\nUse $deploy.", &["deploy"]),
            ("Two marks ``\n$deploy", &["deploy"]),
            // Only the whole name counts, and only of an enabled skill.
            ("$deploy_env", &[]),
            ("pre$deploy", &[]),
            ("$deploy:prod", &[]),
            ("$deploy-all $deployed $deploy2 _$deploy -$deploy", &[]),
            ("$DEPLOY $ deploy ${deploy} deploy", &[]),
            ("$retired", &[]),
            ("$retired and $deploy", &["deploy"]),
            ("$unknown", &[]),
            ("That is $5 a month.", &[]),
            ("$deploy_env then $deploy", &["deploy"]),
        ];
        for ((prompt, expected), given) in cases.iter().zip(skills_for(&cases.map(|(prompt, _)| prompt)).await) {
            assert_eq!(given, *expected, "{prompt}");
        }
    }

    /// The workspace files offered for `query`, folders with a slash at the end.
    fn found(cwd: &Path, query: &str) -> Vec<String> {
        workspace_files(cwd.to_str().unwrap(), query).unwrap().into_iter().map(|f| if f.is_dir { f.path + "/" } else { f.path }).collect()
    }

    #[test]
    fn file_search_in_the_home_folder_stays_out_of_private_places() {
        let Some(dir) = sandbox("file_search_in_the_home_folder_stays_out_of_private_places") else { return };
        let (dir, home) = (dir.canonicalize().unwrap(), dir.join("home").canonicalize().unwrap());
        let private = ["Library", ".codex", ".claude", ".gemini", ".ssh", ".aws", ".gnupg"];
        let asks = ["Desktop", "Documents", "Downloads", "Movies", "Music", "Pictures"];
        let write = |path: PathBuf| { fs::create_dir_all(path.parent().unwrap()).unwrap(); fs::write(path, "").unwrap(); };
        for folder in private.iter().chain(&asks) {
            write(home.join(folder).join("needle"));
            write(home.join(folder).join("project/deep/needle"));
        }
        write(home.join("Library/Application Support/nocap/needle.json"));
        write(home.join("code/app/needle"));
        write(home.join("code/app/Library/needle"));
        write(home.join("code/app/Documents/needle"));
        write(dir.join("outside/needle"));
        for (target, link) in [
            (home.join("Library"), "needle-library"), (home.join(".ssh"), "code/needle-keys"), (home.join("Documents"), "code/needle-documents"),
            (dir.join("outside"), "code/needle-outside"), (dir.join("outside/needle"), "code/needle-file"), (home.clone(), "code/needle-loop"),
        ] {
            symlink(target, home.join(link)).unwrap();
        }
        let everywhere = ["code/app/needle", "code/app/Documents/needle", "code/app/Library/needle"];
        // However the home folder is spelled.
        symlink(&home, dir.join("alias")).unwrap();
        for cwd in [home.clone(), home.join("."), home.join("code/.."), home.join("code/app/../.."), dir.join("alias")] {
            assert_eq!(found(&cwd, "needle"), everywhere, "{cwd:?}");
            let top: Vec<_> = found(&cwd, "").into_iter().filter(|p| p.matches('/').count() == 1 && p.ends_with('/')).collect();
            assert_eq!(top, ["Desktop/", "Documents/", "Downloads/", "Movies/", "Music/", "Pictures/", "code/"], "{cwd:?}");
            for folder in asks { assert!(found(&cwd, folder).contains(&format!("{folder}/")), "{folder} is still offered by name"); }
            for query in ["Application Support", "Library/", ".ssh", ".codex", "nocap", "project", "outside", "loop"] {
                let hits: Vec<_> = found(&cwd, query).into_iter().filter(|p| !p.starts_with("code/app/Library/")).collect();
                assert_eq!(hits, Vec::<String>::new(), "{cwd:?} {query}");
            }
        }
        // A folder opened on purpose is searched, whatever it is called.
        assert_eq!(found(&home.join("Documents/project"), "needle"), ["deep/needle"]);
        assert_eq!(found(&home.join("Documents"), "needle"), ["needle", "project/deep/needle"]);
        assert_eq!(found(&home.join("code/app/Library"), "needle"), ["needle"]);
        assert_eq!(found(&home.join("code"), "needle"), ["app/needle", "app/Documents/needle", "app/Library/needle"], "links stay closed");
    }

    #[tokio::test]
    async fn paired_devices_cannot_open_a_thread_in_a_private_folder() {
        let c = Cli::new();
        let home = c.dir.path("home");
        for folder in ["Library/Application Support/nocap", "Library/Mobile Documents/drive", ".ssh", ".codex/sessions", ".claude/projects", ".gemini", "Projects/app/.git", "Projects/app/src"] {
            fs::create_dir_all(home.join(folder)).unwrap();
        }
        fs::create_dir(c.dir.path("outside")).unwrap();
        for (target, link) in [
            (home.join("Library"), "Projects/library"), (home.join("Library/Application Support"), "Projects/app/support"), (home.join(".ssh"), "Projects/keys"),
            (home.clone(), "Projects/home"), ("/".into(), "Projects/root"), (c.dir.path("outside"), "Projects/outside"), (home.join("Projects/app"), "Projects/link"),
        ] {
            symlink(target, home.join(link)).unwrap();
        }
        let refused = [
            "", "/", "/.", "/Library", "/Library/Application Support", "/Library/Application Support/nocap", "/Library/Mobile Documents/drive",
            "/.ssh", "/.codex", "/.codex/sessions", "/.claude", "/.claude/projects", "/.gemini", "/Projects/..", "/Projects/../Library", "/Projects/app/../../.ssh",
            "/Projects/library", "/Projects/library/Application Support", "/Projects/app/support", "/Projects/app/support/nocap", "/Projects/keys",
            "/Projects/home", "/Projects/home/Library", "/Projects/root", "/Projects/outside", "/Projects/app/.git", "/..",
        ];
        let outside = [PathBuf::from("/"), "/etc".into(), "/Library".into(), "/usr".into(), c.dir.path("work"), c.dir.path("home/../work")].map(|p| p.display().to_string());
        let paths: Vec<_> = refused.iter().flat_map(|p| [format!("~{p}"), format!("{}{p}", home.display())])
            .chain(outside.into_iter().filter(|p| Path::new(p).is_dir())).collect();
        for approvals in [false, true] {
            let remote = c.m.with_remote_scope(true, approvals);
            for (provider, cli) in ALL {
                for path in &paths {
                    let refusal = remote.create_thread(provider, Some(path.clone()), None, None, None, &uid()).await.unwrap_err();
                    assert_eq!(refusal, "remote_cwd_not_allowed", "{cli} in {path}");
                }
            }
        }
        assert!(c.m.list_threads().is_empty() && ALL.iter().all(|(_, cli)| c.pids(cli).is_empty()), "nothing was started");

        // Ordinary folders stay open, also through a link that leads to one.
        let app = home.join("Projects/app").display().to_string();
        for (provider, cli) in ALL {
            for path in ["~/Projects/app", "~/Projects/link", "~/Projects/app/src/.."] {
                let thread = c.m.with_remote_scope(true, true).create_thread(provider, Some(path.into()), None, None, None, &uid()).await.unwrap();
                assert_eq!(thread.cwd.as_ref(), Some(&app), "{cli} in {path}");
            }
        }
        c.m.shutdown().await;
    }

    // ---- 5. Attachments of paired devices ----

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture";
    const PDF: &[u8] = b"%PDF-1.7\nfixture";
    const ATTACHMENTS: &str = "/api/remote/attachments";

    struct Reply { status: u16, headers: HeaderMap, body: Bytes }
    impl Reply {
        async fn of(response: Response) -> Self {
            let (parts, body) = response.into_parts();
            Self { status: parts.status.as_u16(), headers: parts.headers, body: to_bytes(body, usize::MAX).await.unwrap() }
        }
        fn json(&self) -> Value { serde_json::from_slice(&self.body).unwrap() }
        /// The status with the error it came with.
        fn outcome(&self) -> (u16, String) {
            let body: Value = serde_json::from_slice(&self.body).unwrap_or_default();
            (self.status, body["error"].as_str().unwrap_or_default().to_owned())
        }
    }
    async fn respond<S: axum::ServiceExt<Request>>(mut service: S, request: Request) -> S::Response where S::Error: std::fmt::Debug {
        service.call(request).await.unwrap()
    }
    fn percent(text: &str) -> String { text.bytes().map(|b| format!("%{b:02X}")).collect() }

    struct Device { id: String, token: String }
    type Socket = WebSocketStream<DuplexStream>;

    /// Hands a single in-memory connection to `axum::serve`.
    struct Connection(Option<DuplexStream>);
    impl axum::serve::Listener for Connection {
        type Io = DuplexStream;
        type Addr = ();
        async fn accept(&mut self) -> (Self::Io, ()) {
            match self.0.take() { Some(stream) => (stream, ()), None => std::future::pending().await }
        }
        fn local_addr(&self) -> std::io::Result<()> { Ok(()) }
    }

    /// The gateway that paired devices reach, without a port.
    struct Gateway { c: Cli, auth: RemoteAuthStore, router: Router, uploads: PathBuf }
    impl Gateway {
        /// Belongs in a [`sandbox`]: turns only take attachments from the one directory below `$TMPDIR`.
        fn new() -> Self {
            let (c, auth, uploads) = (Cli::new(), RemoteAuthStore::new(), desktop_harness::attachments_dir());
            let bridge = chat_api::remote_bridge_with(Weak::new(), &c.m, auth.clone(), uploads.clone(), Arc::<StagedUploads>::default());
            Self { router: build_remote_router(auth.clone(), bridge), c, auth, uploads }
        }
        fn pair(&self, write: bool) -> Device {
            let invite = self.auth.create_invite_with("https://fixture.invalid", 600, write, false, true);
            let paired = self.auth.redeem_invite(&invite.code, "Fixture").unwrap();
            Device { id: paired.device_id, token: paired.bearer_token }
        }
        async fn http(&self, device: &Device, method: &str, path: &str, headers: &[(&str, &str)], body: impl Into<Body>) -> Reply {
            let mut request = Request::builder().method(method).uri(path).header("authorization", format!("Bearer {}", device.token));
            for (name, value) in headers { request = request.header(*name, *value); }
            Reply::of(respond(self.router.clone().into_service::<Body>(), request.body(body.into()).unwrap()).await).await
        }
        async fn upload(&self, device: &Device) -> Reply {
            self.http(device, "POST", ATTACHMENTS, &[("content-type", "image/png"), ("x-attachment-name", "shot.png")], PNG).await
        }
        async fn read(&self, device: &Device, id: &str) -> Reply { self.http(device, "GET", &format!("{ATTACHMENTS}/{id}"), &[], Body::empty()).await }
        /// Sends a prompt with the attachment over HTTP.
        async fn post(&self, device: &Device, thread: &str, id: &str) -> (u16, String) {
            let turn = json!({"prompt": "look", "command_id": uid(), "attachments": [{"id": id}]}).to_string();
            self.http(device, "POST", &format!("/api/remote/threads/{thread}/turns"), &[("content-type", "application/json")], turn).await.outcome()
        }
        async fn connect(&self, device: &Device) -> Result<Socket, u16> {
            let (client, server) = tokio::io::duplex(64 * 1024);
            tokio::spawn(axum::serve(Connection(Some(server)), self.router.clone()).into_future());
            let mut request = "ws://fixture.invalid/ws/chat".into_client_request().unwrap();
            request.headers_mut().insert("authorization", HeaderValue::from_str(&format!("Bearer {}", device.token)).unwrap());
            match tokio_tungstenite::client_async(request, client).await {
                Ok((socket, _)) => Ok(socket),
                Err(tungstenite::Error::Http(refusal)) => Err(refusal.status().as_u16()),
                Err(other) => panic!("{other}"),
            }
        }
        /// Sends the same prompt over a new WebSocket.
        async fn push(&self, device: &Device, thread: &str, id: &str) -> Result<(), String> { push(&mut self.connect(device).await.unwrap(), thread, id).await }
        fn stored(&self) -> Vec<String> {
            fs::read_dir(&self.uploads).into_iter().flatten().map(|f| f.unwrap().file_name().into_string().unwrap()).collect()
        }
    }
    /// Sends a prompt with the attachment over an open WebSocket. If that is closed instead of answered, the error says so.
    async fn push(socket: &mut Socket, thread: &str, id: &str) -> Result<(), String> {
        let sent = uid();
        let turn = WsClientMsg::SendTurn {
            command_id: sent.clone(), thread_id: thread.into(), prompt: "look".into(), settings: None,
            attachments: vec![AttachmentRef { path: id.into(), mime: None }],
        };
        if socket.send(Message::text(serde_json::to_string(&turn).unwrap())).await.is_err() { return Err("closed".into()); }
        loop {
            match tokio::time::timeout(Duration::from_secs(25), socket.next()).await.expect("an answer to the prompt") {
                Some(Ok(Message::Text(text))) => if let Ok(WsServerMsg::CommandAck { command_id, ok, error, .. }) = serde_json::from_str(&text) && command_id == sent {
                    return if ok { Ok(()) } else { Err(error.unwrap_or_default()) };
                },
                Some(Ok(Message::Close(close))) => return Err(format!("closed {}", close.map_or(0, |c| u16::from(c.code)))),
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return Err("closed".into()),
            }
        }
    }

    #[tokio::test]
    async fn an_upload_is_private_until_a_shared_thread_shows_it() {
        let Some(_) = sandbox("an_upload_is_private_until_a_shared_thread_shows_it") else { return };
        let g = Gateway::new();
        let (a, b, v) = (g.pair(true), g.pair(true), g.pair(false));
        let (thread, other) = (g.c.thread(Provider::Claude).await, g.c.thread(Provider::Claude).await);
        assert_eq!(g.upload(&v).await.outcome(), (403, "write access required".into()));
        assert!(g.stored().is_empty());
        let (hidden, refused) = ((404, "attachment_not_found".to_owned()), Err("attachment_not_found".to_owned()));
        for over_ws in [false, true] {
            let id = g.upload(&a).await.json()["id"].as_str().unwrap().to_owned();
            assert_eq!(g.read(&a, &id).await.body, PNG);
            let before = [&thread, &other].map(|t| g.c.snapshot(t));
            for device in [&b, &v] {
                assert_eq!(g.read(device, &id).await.outcome(), hidden);
                assert_eq!(g.push(device, &thread, &id).await, refused);
            }
            assert_eq!(g.post(&b, &thread, &id).await, (400, "attachment_not_found".into()));
            assert_eq!(g.post(&v, &thread, &id).await, (403, "write access required".into()));
            assert_eq!([&thread, &other].map(|t| g.c.snapshot(t)), before, "a refused prompt leaves no trace");

            if over_ws { g.push(&a, &thread, &id).await.unwrap() } else { assert_eq!(g.post(&a, &thread, &id).await, (200, String::new())) }
            g.c.ended(&thread).await;
            let (_, prompt) = g.c.wire("claude").into_iter().rfind(|(_, line)| line["type"] == "user").unwrap();
            assert!(prompt.to_string().contains(&STANDARD.encode(PNG)), "Claude got the picture");
            for shared in [true, false, true] {
                g.c.m.set_remote_shared(&thread, shared).unwrap();
                for device in [&b, &v] {
                    let reply = g.read(device, &id).await;
                    if shared { assert_eq!((reply.status, &reply.body[..]), (200, PNG)); } else { assert_eq!(reply.outcome(), hidden); }
                }
                if shared { continue; }
                // Nor can it be carried into a thread that is still shared.
                assert_eq!(g.post(&b, &other, &id).await, (400, "attachment_not_found".into()));
                assert_eq!(g.push(&b, &other, &id).await, refused);
                assert_eq!(g.read(&a, &id).await.body, PNG, "its owner keeps it");
            }
        }
        assert!(g.c.snapshot(&other).items.is_empty());
        g.c.m.shutdown().await;
    }

    #[tokio::test]
    async fn a_device_that_is_revoked_or_demoted_loses_its_own_uploads() {
        let Some(_) = sandbox("a_device_that_is_revoked_or_demoted_loses_its_own_uploads") else { return };
        let g = Gateway::new();
        let (a, b) = (g.pair(true), g.pair(true));
        let thread = g.c.thread(Provider::Claude).await;
        let before = g.c.snapshot(&thread);
        let id = g.upload(&a).await.json()["id"].as_str().unwrap().to_owned();
        let hidden = (404, "attachment_not_found".to_owned());

        g.auth.update_device_scopes(&a.id, Some(false), None).unwrap();
        assert_eq!(g.read(&a, &id).await.outcome(), hidden);
        assert_eq!(g.post(&a, &thread, &id).await, (403, "write access required".into()));
        assert_eq!(g.push(&a, &thread, &id).await, Err("attachment_not_found".into()));
        g.auth.update_device_scopes(&a.id, Some(true), None).unwrap();
        assert_eq!(g.read(&a, &id).await.body, PNG);

        let mut open = g.connect(&a).await.unwrap();
        assert_eq!(push(&mut open, &thread, &uid()).await, Err("attachment_not_found".into()), "the socket works");
        assert!(g.auth.revoke_device(&a.id));
        let gone = (401, "unauthorized".to_owned());
        assert_eq!(g.read(&a, &id).await.outcome(), gone);
        assert_eq!(g.upload(&a).await.outcome(), gone);
        assert_eq!(g.post(&a, &thread, &id).await, gone);
        assert_eq!(g.connect(&a).await.err(), Some(401));
        let refusal = push(&mut open, &thread, &id).await.unwrap_err();
        assert!(refusal.starts_with("closed") || refusal == "attachment_not_found", "{refusal}");

        // It is nobody else's either, not even the same phone's once it is paired again.
        for device in [&b, &g.pair(true)] {
            assert_eq!(g.read(device, &id).await.outcome(), hidden);
            assert_eq!(g.post(device, &thread, &id).await, (400, "attachment_not_found".into()));
            assert_eq!(g.push(device, &thread, &id).await, Err("attachment_not_found".into()));
        }
        assert_eq!(g.c.snapshot(&thread), before);
        g.c.m.shutdown().await;
    }

    #[tokio::test]
    async fn an_attachment_id_is_never_a_path() {
        let Some(_) = sandbox("an_attachment_id_is_never_a_path") else { return };
        let g = Gateway::new();
        let (a, thread) = (g.pair(true), g.c.thread(Provider::Claude).await);
        let before = g.c.snapshot(&thread);
        let id = g.upload(&a).await.json()["id"].as_str().unwrap().to_owned();
        let mut socket = g.connect(&a).await.unwrap();
        // What a path would reach: a file beside the uploads, one among them that nobody uploaded, and a link out of there.
        let secret = g.uploads.with_file_name("store.json");
        fs::write(&secret, "{}").unwrap();
        let (planted, link) = (format!("{}-file.json", Uuid::new_v4()), format!("{}-image.png", Uuid::new_v4()));
        fs::write(g.uploads.join(&planted), "{}").unwrap();
        symlink(&secret, g.uploads.join(&link)).unwrap();

        let (absolute, around, long) = (g.uploads.join(&id).display().to_string(), format!("../nocap-attachments/{id}"), "a".repeat(181));
        for path in [
            "../store.json", "..", ".", "./store.json", ".hidden.png", "/etc/passwd", "a/b.png", "a\\b.png", "..\\store.json", "%2e%2e%2fstore.json",
            "a b.png", "a\0.png", "스크린샷.png", "file:///etc/passwd", "~/.ssh/id_rsa", &absolute, &around, &long,
        ] {
            assert_eq!(g.post(&a, &thread, path).await, (400, "attachment_not_allowed".into()), "{path:?}");
            assert_eq!(push(&mut socket, &thread, path).await, Err("attachment_not_allowed".into()), "{path:?}");
            assert_eq!(g.read(&a, &percent(path)).await.outcome(), (400, "attachment_not_allowed".into()), "{path:?}");
        }
        assert_eq!(g.post(&a, &thread, "").await, (400, "attachment_not_allowed".into()));
        assert_eq!(push(&mut socket, &thread, "").await, Err("attachment_not_allowed".into()));
        for unknown in ["store.json", "passwd", "shot.png", &planted, &link, &id.to_uppercase()] {
            assert_eq!(g.post(&a, &thread, unknown).await, (400, "attachment_not_found".into()), "{unknown}");
            assert_eq!(push(&mut socket, &thread, unknown).await, Err("attachment_not_found".into()), "{unknown}");
            assert_eq!(g.read(&a, unknown).await.outcome(), (404, "attachment_not_found".into()), "{unknown}");
        }
        assert_eq!(g.c.snapshot(&thread), before);
        push(&mut socket, &thread, &id).await.unwrap();
        g.c.m.shutdown().await;
    }

    /// Uploads to the desktop endpoint and as a paired device, then reads the file back the same way.
    async fn round_trips(g: &Gateway, device: &Device, headers: &[(&str, &str)], body: &[u8]) -> [(Reply, Option<Reply>); 2] {
        let header_map: HeaderMap = headers.iter().map(|(k, v)| (HeaderName::try_from(*k).unwrap(), HeaderValue::from_str(v).unwrap())).collect();
        let id = |reply: &Reply| (reply.status == 200).then(|| reply.json()["id"].as_str().unwrap().to_owned());
        let desktop = Reply::of(desktop_harness::store_request(g.uploads.clone(), header_map, Bytes::copy_from_slice(body)).await).await;
        let desktop_file = match id(&desktop) {
            Some(id) => Some(Reply::of(desktop_harness::serve_attachment_file(&g.uploads, &id, &HeaderMap::new())).await),
            None => None,
        };
        let remote = g.http(device, "POST", ATTACHMENTS, headers, body.to_vec()).await;
        let remote_file = match id(&remote) { Some(id) => Some(g.read(device, &id).await), None => None };
        [(desktop, desktop_file), (remote, remote_file)]
    }

    #[tokio::test]
    async fn json_files_are_kept_byte_for_byte_and_envelopes_still_work() {
        let Some(_) = sandbox("json_files_are_kept_byte_for_byte_and_envelopes_still_work") else { return };
        let g = Gateway::new();
        let a = g.pair(true);
        let envelope = |name: &str, mime: &str, bytes: &[u8]| json!({"name": name, "mime": mime, "data_base64": STANDARD.encode(bytes)}).to_string();
        let lookalike = envelope("shot.png", "image/png", PNG);
        for content in [
            lookalike.as_str(), r#"{"name":"a.png","mime":"image/png","data_base64":"not base64"}"#, "{\r\n\t\"b\": 1.10,\r\n\t\"a\": 12345678901234567890, \"a\": \"\\u00e9\"\r\n}\r\n",
            "\u{FEFF}{}", " [ 1e400 ] ", "null", "\"텍스트\"", "{ broken",
        ] {
            for (mime, name, shown) in [
                ("application/json", "config.json", "config.json"), ("application/json; charset=utf-8", "%EC%84%A4%EC%A0%95.json", "설정.json"), ("Application/JSON", "package.lock.JSON", "package.lock.json"),
            ] {
                for (reply, file) in round_trips(&g, &a, &[("content-type", mime), ("x-attachment-name", name)], content.as_bytes()).await {
                    let file = file.unwrap_or_else(|| panic!("{content:?}: {:?}", reply.outcome()));
                    let stored = reply.json();
                    assert_eq!((stored["name"].as_str(), stored["mime"].as_str(), stored["size"].as_u64()), (Some(shown), Some("application/json"), Some(content.len() as u64)));
                    assert_eq!(file.body, content.as_bytes(), "{mime} {name}");
                    assert_eq!(fs::read(g.uploads.join(stored["id"].as_str().unwrap())).unwrap(), content.as_bytes());
                }
            }
        }

        // Without the header, JSON is still the envelope older clients send.
        let json = [("content-type", "application/json")];
        for (body, content, shown) in [(&lookalike, PNG, "shot.png"), (&envelope("config.json", "application/json", lookalike.as_bytes()), lookalike.as_bytes(), "config.json")] {
            for (reply, file) in round_trips(&g, &a, &json, body.as_bytes()).await { assert_eq!((reply.json()["name"].as_str(), &file.unwrap().body[..]), (Some(shown), content)); }
        }
        let stored = g.stored().len();
        for (body, error) in [
            ("", "invalid request body"), ("{", "invalid request body"), ("null", "invalid request body"), ("[]", "invalid request body"), ("{}", "invalid request body"),
            (r#"{"name":"a.png","mime":"image/png"}"#, "invalid request body"), (r#"{"name":1,"mime":"image/png","data_base64":""}"#, "invalid request body"),
            (r#"{"name":"a.png","mime":"image/png","data_base64":"not base64"}"#, "invalid_base64"), (r#"{"name":"a.png","mime":"image/png","data_base64":""}"#, "empty_attachment"),
        ] {
            for (reply, _) in round_trips(&g, &a, &json, body.as_bytes()).await { assert_eq!(reply.outcome(), (400, error.into()), "{body}"); }
        }
        assert_eq!(g.stored().len(), stored);
    }

    /// The name in a `Content-Disposition`, taken apart as RFC 5987 demands: only its characters, and valid UTF-8.
    fn utf8_filename(disposition: &str) -> String {
        let mut left = disposition.split_once("; filename*=UTF-8''").unwrap().1.bytes();
        let mut name = Vec::new();
        while let Some(b) = left.next() {
            assert!(b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~%".contains(&b), "{disposition}");
            if b != b'%' { name.push(b); continue; }
            let hex = [left.next().unwrap(), left.next().unwrap()].map(|h| char::from(h).to_digit(16).unwrap() as u8);
            name.push(hex[0] << 4 | hex[1]);
        }
        String::from_utf8(name).unwrap()
    }

    #[tokio::test]
    async fn korean_names_are_shown_composed_and_stored_in_ascii() {
        let Some(_) = sandbox("korean_names_are_shown_composed_and_stored_in_ascii") else { return };
        let g = Gateway::new();
        let a = g.pair(true);
        for (composed, decomposed, ext, mime, bytes, on_disk) in [
            ("\u{C2A4}\u{D06C}\u{B9B0}\u{C0F7}", "\u{1109}\u{1173}\u{110F}\u{1173}\u{1105}\u{1175}\u{11AB}\u{1109}\u{1163}\u{11BA}", "png", "image/png", PNG, "image.png"),
            ("\u{D68C}\u{C758}\u{B85D}", "\u{1112}\u{116C}\u{110B}\u{1174}\u{1105}\u{1169}\u{11A8}", "pdf", "application/pdf", PDF, "file.pdf"),
        ] {
            assert_ne!(composed, decomposed);
            let shown = format!("{composed}.{ext}");
            for stem in [composed, decomposed] {
                let names = [
                    format!("{stem}.{ext}"), format!("../../{stem}.{ext}"), format!("/Users/me/Library/{stem}.{ext}"), format!("..\\..\\{stem}.{ext}"), format!("C:\\Temp\\{stem}.{ext}"),
                    format!("\u{202E}{stem}\u{202C}.{ext}"), format!("\u{2066}{stem}.{ext}\u{2069}"), format!("\u{200F}{stem}\u{200E}\u{061C}.{ext}"), format!("\r\n\t{stem}\0\u{7F}\u{85}.{ext}"),
                    format!("..{stem}...{ext}"), format!(" -_{stem}_- .{ext}"), format!("a/\u{202E}/../{stem}\u{2028}.{ext}"),
                ];
                for name in names {
                    let encoded = percent(&name);
                    let envelope = json!({"name": name, "mime": mime, "data_base64": STANDARD.encode(bytes)}).to_string();
                    let raw = round_trips(&g, &a, &[("content-type", mime), ("x-attachment-name", &encoded)], bytes).await;
                    let enveloped = round_trips(&g, &a, &[("content-type", "application/json")], envelope.as_bytes()).await;
                    for (reply, file) in raw.into_iter().chain(enveloped) {
                        let (stored, file) = (reply.json(), file.unwrap());
                        assert_eq!(stored["name"], shown, "{name:?}");
                        assert_eq!(file.body, bytes);
                        let disposition = file.headers["content-disposition"].to_str().unwrap();
                        assert!(disposition.starts_with(&format!("inline; filename=\"{on_disk}\"; filename*=UTF-8''")), "{disposition}");
                        assert_eq!(utf8_filename(disposition), shown, "{name:?}");
                        let (uuid, rest) = stored["id"].as_str().unwrap().split_at(36);
                        assert!(Uuid::parse_str(uuid).is_ok() && rest == format!("-{on_disk}"), "{uuid}{rest}");
                    }
                }
            }
        }
        let mode = |path: &Path| fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777;
        let stored = g.stored();
        assert_eq!((stored.len(), mode(&g.uploads)), (2 * 2 * 12 * 4, 0o700));
        for name in stored { assert!(name.is_ascii() && mode(&g.uploads.join(&name)) == 0o600, "{name}"); }
    }

}
