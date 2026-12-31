//! Guards the rule that the CLIs stay stock. A normal CLI turn carries only what the user typed, and a flood of
//! subagents stays apart from the parent's answer. Deliberate exceptions: the one-time text that carries an earlier
//! conversation into a CLI, the notes that name attached files, and API-credit mode, which has no CLI underneath.
#[allow(dead_code)] // This guard exercises a subset of the harness.
#[path = "../src/harness/mod.rs"]
mod harness;

use chat_protocol::*;
use harness::{HarnessManager, ReplayResult};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    future::Future,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

/// `HISTORY` in the harness: how many events a thread can replay.
const RING: usize = 2048;
const SUBAGENTS: usize = 50;
const ANSWER: &str = "All fifty agents are back.";
const SUBAGENT_MARK: &str = "SUBAGENT-";

// tempfile is not a direct dev-dependency. Atomically create a private fixture directory.
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("nocap-zero-injection-{}", Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let fixture = Self(path.canonicalize().unwrap());
        fs::create_dir(fixture.0.join("work")).unwrap();
        fixture.install("claude", CLAUDE);
        fixture.install("codex", CODEX);
        fixture
    }
    fn install(&self, name: &str, body: &str) {
        let path = self.0.join(name);
        fs::write(&path, format!("#!/usr/bin/python3\n{PRELUDE}\n{body}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fn manager(&self) -> HarnessManager {
        HarnessManager::with_binaries(self.0.join("codex"), self.0.join("claude"), self.0.join("agy"))
            .with_workspace_home(self.0.clone())
    }
    fn cwd(&self) -> String {
        self.0.join("work").display().to_string()
    }
    /// Every line a CLI read from stdin.
    fn wire(&self, name: &str) -> Vec<Value> {
        self.lines(&format!("{name}.log"))
    }
    /// The arguments of every launch of a CLI.
    fn launches(&self, name: &str) -> Vec<Value> {
        self.lines(&format!("{name}.argv"))
    }
    fn lines(&self, file: &str) -> Vec<Value> {
        let text = fs::read_to_string(self.0.join(file)).unwrap();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // A failed test can still have a CLI writing its log here.
        let _ = fs::remove_dir_all(&self.0);
    }
}

const PRELUDE: &str = r#"
import sys, json
from pathlib import Path
root = Path(__file__).resolve().parent
name = Path(__file__).name
def emit(frame):
    print(json.dumps(frame, ensure_ascii=False), flush=True)
def launched():
    with (root / (name + '.argv')).open('a') as f:
        f.write(json.dumps(sys.argv[1:]) + '\n')
def frames():
    for line in sys.stdin.buffer:
        with (root / (name + '.log')).open('ab') as f:
            f.write(line)
        yield json.loads(line)
"#;

/// Answers every prompt with a bare result, except `flood <chunks>`, `launch`, `next` and `hold`, which keeps the turn
/// open until `release`.
const CLAUDE: &str = r#"
if sys.argv[1:] == ['--version']:
    print('fixture 1.0')
    sys.exit(0)
launched()
def frame(kind, parent, **fields):
    emit(dict(type=kind, parent_tool_use_id=parent, **fields))
def stream(parent, kind, **fields):
    frame('stream_event', parent, event=dict(type=kind, **fields))
def message_start(parent, message):
    stream(parent, 'message_start', message=dict(id=message))
def block_start(parent):
    stream(parent, 'content_block_start', index=0, content_block=dict(type='text', text=''))
def delta(parent, text):
    stream(parent, 'content_block_delta', index=0, delta=dict(type='text_delta', text=text))
def assistant(parent, message, *blocks):
    frame('assistant', parent, message=dict(id=message, content=list(blocks)))
def said(text):
    return dict(type='text', text=text)
def tool(id, name):
    return dict(type='tool_use', id=id, name=name, input={})
def returned(parent, id, text):
    frame('user', parent, message=dict(role='user', content=[dict(type='tool_result', tool_use_id=id, content=text)]))
def answer(message, *chunks):
    message_start(None, message)
    block_start(None)
    for chunk in chunks: delta(None, chunk)
    assistant(None, message, said(''.join(chunks)))
def done():
    emit(dict(type='result', subtype='success', is_error=False, result='', usage=dict(input_tokens=1, output_tokens=1)))

def flood(chunks):
    kids = [f'{n:02}' for n in range(50)]
    part = lambda k, c: f'SUBAGENT-{k}.{c} 답변 '
    assistant(None, 'parent-1', *[tool(f'agent-{k}', 'Agent') for k in kids])
    for k in kids: message_start(f'agent-{k}', f'sub-{k}')
    for k in kids: block_start(f'agent-{k}')
    for c in range(chunks):
        for k in kids: delta(f'agent-{k}', part(k, c))
    for k in kids: assistant(f'agent-{k}', f'sub-{k}', said(''.join(part(k, c) for c in range(chunks))))
    for k in kids: assistant(f'agent-{k}', f'sub-{k}', tool(f'read-{k}', 'Read'))
    for k in kids: returned(f'agent-{k}', f'read-{k}', f'read {k}')
    for k in kids: returned(None, f'agent-{k}', f'report {k}')
    answer('parent-2', 'All fifty agents ', 'are back.')
    done()
def launch():
    assistant(None, 'p1', tool('agent-00', 'Agent'))
    returned(None, 'agent-00', 'running in the background')
    answer('p2', 'first ', 'answer')
    done()
def late():
    message_start(None, 'p3')
    block_start(None)
    delta(None, 'second ')
    message_start('agent-00', 'sub-late')
    block_start('agent-00')
    delta('agent-00', 'SUBAGENT-late ')
    delta(None, 'answer')
    delta('agent-00', 'finding')
    assistant('agent-00', 'sub-late', said('SUBAGENT-late finding'))
    assistant('agent-00', 'sub-late', tool('read-late', 'Read'))
    returned('agent-00', 'read-late', 'late read')
    assistant(None, 'p3', said('second answer'))
    done()

held = False
for r in frames():
    if r['type'] == 'control_request':
        emit(dict(type='control_response', response=dict(subtype='success', request_id=r['request_id'], response={})))
        continue
    prompt = r['message']['content'][0]['text']
    emit(dict(type='system', subtype='init', session_id='cl-1', model='sonnet'))
    if prompt.startswith('flood '): flood(int(prompt[6:]))
    elif prompt == 'launch': launch()
    elif prompt == 'next': late()
    elif prompt == 'hold': held = True
    elif prompt == 'release' or not held:
        held = False
        done()
"#;

/// Echoes every user message as the real one does and ends the turn at once, or on `release` after a `hold`.
const CODEX: &str = r#"
launched()
turn, count, held = None, 0, False
def note(method, **params):
    emit(dict(method=method, params=dict(threadId='cx-1', **params)))
for r in frames():
    method, params = r.get('method'), r.get('params', {})
    if method == 'initialized': continue
    count += 1
    if method == 'thread/start': result = dict(thread=dict(id='cx-1'), model='m')
    elif method == 'skills/list': result = dict(data=[])
    elif method == 'turn/start':
        turn = f'turn-{count}'
        result = dict(turn=dict(id=turn, status='inProgress'))
    elif method == 'turn/steer': result = dict(turnId=turn)
    else: result = {}
    emit(dict(id=r['id'], result=result))
    if method not in ('turn/start', 'turn/steer'): continue
    text = params['input'][0]['text']
    note('item/completed', turnId=turn, item=dict(id=f'user-{count}', type='userMessage', content=[dict(type='text', text=text)]))
    if text == 'hold': held = True
    elif text == 'release' or not held:
        held = False
        note('turn/completed', turn=dict(id=turn, status='completed'))
"#;

async fn bounded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), future).await.expect("the harness stalled")
}
/// Polls instead of subscribing: a flood can outrun a subscriber.
async fn settled(m: &HarnessManager, id: &str) -> ThreadSnapshot {
    bounded(async {
        loop {
            let snap = m.get_snapshot(id).unwrap();
            if snap.thread.active_turn_id.is_none() {
                return snap;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}
async fn create(m: &HarnessManager, f: &Fixture, p: Provider) -> String {
    bounded(m.create_thread(p, Some(f.cwd()), None, None, None, "create")).await.unwrap().thread_id
}
async fn send(m: &HarnessManager, id: &str, prompt: &str) -> String {
    bounded(m.send_turn(id, prompt, None, &Uuid::new_v4().to_string())).await.unwrap().turn_id
}
fn replay(m: &HarnessManager, id: &str, after: u64) -> Vec<HarnessEvent> {
    match m.replay_since(id, None, after) {
        ReplayResult::Events(events) => events,
        other => panic!("expected a replay from {after}: {other:?}"),
    }
}
fn completions(events: &[HarnessEvent]) -> Vec<(&str, &str)> {
    let ended = events.iter().filter_map(|e| match &e.payload {
        HarnessEventPayload::TurnCompleted { turn_id, status, .. } => Some((turn_id.as_str(), status.as_str())),
        _ => None,
    });
    ended.collect()
}
fn user_texts(snap: &ThreadSnapshot) -> Vec<&str> {
    snap.items.iter().filter(|i| i.role == ChatRole::User).map(|i| i.text.as_str()).collect()
}

const PROMPTS: [&str; 10] = [
    "  spaces around  ",
    "one\r\ntwo\r\n",
    "\tcolumn\tcolumn\t",
    "한글 입력",
    "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}",
    "👩🏽‍💻 🇰🇷",
    "before\u{2028}after\u{2029}",
    r#"say "hi" and 'bye' \n C:\tmp\"#,
    "--system-prompt=x",
    "```sh\necho 1\n```\n",
];
/// Types every prompt as a turn of its own, then all of them again while one turn is held open. Returns that turn and
/// everything typed, in order.
async fn type_everything<'a>(m: &HarnessManager, id: &str, prompts: &[&'a str]) -> (String, Vec<&'a str>) {
    assert!(prompts.iter().all(|p| !p.trim_start().starts_with('/')), "slash commands have their own test");
    for prompt in prompts {
        send(m, id, prompt).await;
        settled(m, id).await;
    }
    let turn = send(m, id, "hold").await;
    for prompt in prompts.iter().copied().chain(["release"]) {
        bounded(m.steer_turn(id, &turn, prompt, &Uuid::new_v4().to_string())).await.unwrap();
    }
    let typed = prompts.iter().copied().chain(["hold"]).chain(prompts.iter().copied()).chain(["release"]);
    (turn, typed.collect())
}

#[test]
fn sources_contain_no_injection_flags() {
    const FORBIDDEN: [&str; 11] = [
        "--system-prompt",
        "--append-system-prompt",
        "--agents",
        "--mcp-config",
        "--plugin-dir",
        "developerInstructions",
        "baseInstructions",
        "model_instructions_file",
        "developer_instructions",
        "systemPrompt",
        "appendSystemPrompt",
    ];
    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // The sources that start a CLI with a user's prompt. `local_isolation.rs` names some of these flags, but only to
    // parse them.
    let mut paths = Vec::from(["src/harness", "src/bots", "src/sessions.rs", "src/mcp.rs"].map(|p| crate_root.join(p)));
    let (mut scanned, mut found) = (HashSet::new(), Vec::new());
    while let Some(path) = paths.pop() {
        if path.is_dir() {
            paths.extend(fs::read_dir(path).unwrap().map(|entry| entry.unwrap().path()));
            continue;
        }
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let file = path.strip_prefix(crate_root).unwrap().display().to_string();
        let source = fs::read_to_string(&path).unwrap();
        // Some files have single test helpers further up, so only the test module ends the shipped part.
        let shipped = source.split_once("\n#[cfg(test)]\nmod tests {").map_or(source.as_str(), |(code, _)| code);
        for (n, line) in shipped.lines().enumerate() {
            found.extend(FORBIDDEN.iter().filter(|flag| line.contains(**flag)).map(|flag| format!("{file}:{} {flag}", n + 1)));
        }
        scanned.insert(file);
    }
    for file in [
        "src/harness/claude.rs", "src/harness/codex.rs", "src/harness/antigravity.rs", "src/bots/runner.rs", "src/sessions.rs",
        "src/mcp.rs",
    ] {
        assert!(scanned.contains(file), "{file} was not scanned");
    }
    assert!(found.is_empty(), "the CLIs must stay stock: {found:?}");
}

#[tokio::test]
async fn claude_gets_exactly_what_the_user_typed() {
    let f = Fixture::new();
    let m = f.manager();
    let id = create(&m, &f, Provider::Claude).await;
    let (_, typed) = type_everything(&m, &id, &PROMPTS).await;
    let snap = settled(&m, &id).await;

    let argv = json!([
        "-p", "--verbose", "--input-format", "stream-json", "--output-format", "stream-json",
        "--include-partial-messages", "--permission-prompt-tool", "stdio",
        r#"--settings={"disableRemoteControl":true,"remoteControlAtStartup":false}"#,
    ]);
    assert_eq!(f.launches("claude"), [argv]);
    let mut expected = vec![json!({"type":"control_request","request_id":"c1","request":{"subtype":"initialize","hooks":null}})];
    expected.extend(typed.iter().map(|p| {
        json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":p}]},"parent_tool_use_id":null})
    }));
    assert_eq!(f.wire("claude"), expected);
    assert_eq!(user_texts(&snap), typed);
    assert_eq!((snap.thread.status, snap.thread.last_error.as_deref()), (ThreadRunStatus::Idle, None));
    bounded(m.shutdown()).await;
}

#[tokio::test]
async fn codex_gets_exactly_what_the_user_typed() {
    let f = Fixture::new();
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    let prompts: Vec<&str> = PROMPTS.into_iter().chain(["run $name please"]).collect();
    let (held, typed) = type_everything(&m, &id, &prompts).await;
    let snap = settled(&m, &id).await;

    assert_eq!(f.launches("codex"), [json!(["app-server", "--listen", "stdio://"])]);
    let cwd = f.cwd();
    let mut expected = vec![
        json!(["initialize", {"clientInfo":{"name":"nocap","title":"nocap","version":"1.7.0"},"capabilities":{"experimentalApi":true}}]),
        json!(["initialized", null]),
        json!(["thread/start", {"cwd":cwd}]),
    ];
    let (turns, steers) = typed.split_at(prompts.len() + 1);
    for prompt in turns {
        // Looking up a skill the user named is a query of its own and adds nothing to the turn.
        if prompt.contains("$name") {
            expected.push(json!(["skills/list", {"cwds":[cwd]}]));
        }
        let input = json!([{"type":"text","text":prompt}]);
        expected.push(json!(["turn/start", {"cwd":cwd,"threadId":"cx-1","input":input}]));
    }
    for prompt in steers {
        if prompt.contains("$name") {
            expected.push(json!(["skills/list", {"cwds":[cwd]}]));
        }
        let input = json!([{"type":"text","text":prompt}]);
        expected.push(json!(["turn/steer", {"threadId":"cx-1","expectedTurnId":held,"input":input}]));
    }
    let sent: Vec<Value> = f.wire("codex").iter().map(|r| json!([r["method"], r["params"]])).collect();
    assert_eq!(sent, expected);
    assert_eq!(user_texts(&snap), typed);
    assert_eq!((snap.thread.status, snap.thread.last_error.as_deref()), (ThreadRunStatus::Idle, None));
    bounded(m.shutdown()).await;
}

#[tokio::test]
async fn slash_prompts_only_lose_leading_whitespace() {
    const TYPED: &str = "  /fixture-cmd a  b ";
    const SENT: &str = "/fixture-cmd a  b ";
    let f = Fixture::new();
    let m = f.manager();
    let id = create(&m, &f, Provider::Claude).await;
    send(&m, &id, TYPED).await;
    let snap = settled(&m, &id).await;
    let content = json!([{"type":"text","text":SENT}]);
    assert_eq!(f.wire("claude").last().unwrap()["message"]["content"], content);
    assert_eq!(user_texts(&snap), [TYPED], "the chat shows what was typed");
    let snap = steer_held(&m, &id, TYPED).await;
    let wire = f.wire("claude");
    assert_eq!(wire[wire.len() - 2]["message"]["content"], content);
    assert_eq!(user_texts(&snap), [TYPED, "hold", TYPED, "release"], "the chat shows what was typed");

    let id = create_codex(&m, &f).await;
    send(&m, &id, TYPED).await;
    let snap = settled(&m, &id).await;
    assert_eq!(user_texts(&snap), [SENT], "Codex reports back the message it was sent");
    let last = f.wire("codex").pop().unwrap();
    assert_eq!((&last["method"], &last["params"]["input"]), (&json!("turn/start"), &content));
    let snap = steer_held(&m, &id, TYPED).await;
    let wire = f.wire("codex");
    let steer = &wire[wire.len() - 2];
    assert_eq!((&steer["method"], &steer["params"]["input"]), (&json!("turn/steer"), &content));
    assert_eq!(user_texts(&snap), [SENT, "hold", SENT, "release"], "Codex reports back the message it was sent");
    bounded(m.shutdown()).await;
}
/// Steers a held turn with `prompt`, then releases it. The CLI reads `prompt` second to last.
async fn steer_held(m: &HarnessManager, id: &str, prompt: &str) -> ThreadSnapshot {
    let turn = send(m, id, "hold").await;
    for prompt in [prompt, "release"] {
        bounded(m.steer_turn(id, &turn, prompt, &Uuid::new_v4().to_string())).await.unwrap();
    }
    settled(m, id).await
}
/// A second thread on a manager that already used the command id of [`create`].
async fn create_codex(m: &HarnessManager, f: &Fixture) -> String {
    bounded(m.create_thread(Provider::Codex, Some(f.cwd()), None, None, None, "create codex")).await.unwrap().thread_id
}

type Row = (String, ChatItemKind, Option<String>, String);
fn subagent_text(n: usize, chunks: usize) -> String {
    (0..chunks).map(|c| format!("{SUBAGENT_MARK}{n:02}.{c} 답변 ")).collect()
}
/// What a flood leaves in the chat after the user's message: ID, kind, parent and text, in order.
fn flood_rows(chunks: usize) -> Vec<Row> {
    let each = |row: &dyn Fn(usize) -> Row| (0..SUBAGENTS).map(row).collect::<Vec<_>>();
    let parent = |n: usize| Some(format!("agent-{n:02}"));
    let mut rows = each(&|n| (format!("agent-{n:02}"), ChatItemKind::Subagent, None, format!("report {n:02}")));
    rows.extend(each(&|n| (format!("sub-{n:02}:0"), ChatItemKind::Message, parent(n), subagent_text(n, chunks))));
    rows.extend(each(&|n| (format!("read-{n:02}"), ChatItemKind::ToolCall, parent(n), format!("read {n:02}"))));
    rows.push(("parent-2:0".into(), ChatItemKind::Message, None, ANSWER.into()));
    rows
}
fn assert_whole_flood(snap: &ThreadSnapshot, turn: &str, chunks: usize) {
    assert_eq!(snap.items.len(), 3 * SUBAGENTS + 2);
    let ids: HashSet<&str> = snap.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids.len(), snap.items.len(), "an item ID was used twice");
    let (user, rest) = snap.items.split_first().unwrap();
    assert_eq!((user.role, user.kind, user.text.as_str()), (ChatRole::User, ChatItemKind::Message, format!("flood {chunks}").as_str()));
    let rows: Vec<Row> = rest.iter().map(|i| (i.id.clone(), i.kind, i.parent_tool_use_id.clone(), i.text.clone())).collect();
    assert_eq!(rows, flood_rows(chunks));
    assert!(snap.items.iter().all(|i| i.turn_id.as_deref() == Some(turn)), "an item left its turn");
    assert!(rest.iter().all(|i| i.status.as_deref() == Some("completed")), "an item never settled");
    let answers: Vec<_> = snap.items.iter()
        .filter(|i| i.role == ChatRole::Assistant && i.kind == ChatItemKind::Message && i.parent_tool_use_id.is_none())
        .map(|i| i.text.as_str())
        .collect();
    assert_eq!(answers, [ANSWER]);
    assert_eq!((snap.thread.status, snap.thread.last_error.as_deref()), (ThreadRunStatus::Idle, None));
}

#[tokio::test]
async fn fifty_interleaved_subagents_settle_without_loss_or_leaks() {
    const CHUNKS: usize = 4;
    let f = Fixture::new();
    let m = f.manager();
    let id = create(&m, &f, Provider::Claude).await;
    let before = m.get_snapshot(&id).unwrap();
    let turn = send(&m, &id, &format!("flood {CHUNKS}")).await;
    let snap = settled(&m, &id).await;
    assert_whole_flood(&snap, &turn, CHUNKS);

    let events = replay(&m, &id, 0);
    assert!(events.len() < RING);
    assert!(events.iter().map(|e| e.seq).eq(1..=snap.seq), "the event log has a gap");
    assert_eq!(completions(&events), [(turn.as_str(), "completed")]);
    assert!(events.iter().filter(|e| e.item_id.is_some()).all(|e| e.turn_id.as_ref() == Some(&turn)));

    let mut streamed: BTreeMap<&str, String> = BTreeMap::new();
    for event in &events {
        if let HarnessEventPayload::TextDelta { item_id, delta } = &event.payload {
            streamed.entry(item_id).or_default().push_str(delta);
        }
    }
    assert_eq!(streamed.len(), SUBAGENTS + 1);
    for (item_id, text) in streamed {
        let item = snap.items.iter().find(|i| i.id == item_id).unwrap();
        assert_eq!(item.text, text, "{item_id}");
    }

    // A client that saw the chat before the flood ends up with the same chat.
    let seen = before.seq;
    let mut client = OrderedThreadState::from_snapshot(before);
    for event in events.into_iter().filter(|e| e.seq > seen) {
        assert_eq!(client.apply_event(event), ApplyOutcome::Applied(1));
    }
    assert!(client.snapshot == snap, "the replayed chat differs from the live one");
    bounded(m.shutdown()).await;
}

#[tokio::test]
async fn replay_stays_bounded_when_the_flood_exceeds_the_ring() {
    const CHUNKS: usize = 50;
    let f = Fixture::new();
    let m = f.manager();
    let id = create(&m, &f, Provider::Claude).await;
    let turn = send(&m, &id, &format!("flood {CHUNKS}")).await;
    let snap = settled(&m, &id).await;
    assert_whole_flood(&snap, &turn, CHUNKS);
    assert!(snap.seq > RING as u64);

    let ReplayResult::HistoryExpired { epoch, earliest_seq } = m.replay_since(&id, None, 0) else {
        panic!("the start of the flood should be gone")
    };
    assert_eq!((epoch.as_str(), earliest_seq), (snap.epoch.as_str(), snap.seq - RING as u64 + 1));
    assert!(matches!(m.replay_since(&id, None, earliest_seq - 2), ReplayResult::HistoryExpired { .. }));
    let kept = replay(&m, &id, earliest_seq - 1);
    assert_eq!(kept.len(), RING);
    assert!(kept.iter().map(|e| e.seq).eq(earliest_seq..=snap.seq), "the event log has a gap");
    assert_eq!(completions(&kept), [(turn.as_str(), "completed")]);
    bounded(m.shutdown()).await;
}

#[tokio::test]
async fn late_background_subagent_output_stays_with_its_turn() {
    let f = Fixture::new();
    let m = f.manager();
    let id = create(&m, &f, Provider::Claude).await;
    let first = send(&m, &id, "launch").await;
    settled(&m, &id).await;
    let second = send(&m, &id, "next").await;
    let snap = settled(&m, &id).await;
    assert_ne!(first, second);

    let rows: Vec<_> = snap.items.iter()
        .filter(|i| i.role != ChatRole::User)
        .map(|i| (i.id.as_str(), i.turn_id.as_deref(), i.parent_tool_use_id.as_deref(), i.text.as_str()))
        .collect();
    let (one, two) = (Some(first.as_str()), Some(second.as_str()));
    assert_eq!(rows, [
        ("agent-00", one, None, "running in the background"),
        ("p2:0", one, None, "first answer"),
        ("p3:0", two, None, "second answer"),
        ("sub-late:0", one, Some("agent-00"), "SUBAGENT-late finding"),
        ("read-late", one, Some("agent-00"), "late read"),
    ]);
    let events = replay(&m, &id, 0);
    for event in &events {
        let turn = match event.item_id.as_deref() {
            Some("sub-late:0" | "read-late") => one,
            Some("p3:0") => two,
            _ => continue,
        };
        assert_eq!(event.turn_id.as_deref(), turn, "{event:?}");
    }
    assert_eq!(completions(&events), [(first.as_str(), "completed"), (second.as_str(), "completed")]);
    assert_eq!(snap.thread.status, ThreadRunStatus::Idle);
    bounded(m.shutdown()).await;
}

#[tokio::test]
async fn handover_leaves_out_subagent_text() {
    const NEXT: &str = "carry on in Codex";
    let f = Fixture::new();
    let m = f.manager();
    let id = create(&m, &f, Provider::Claude).await;
    let turn = send(&m, &id, "flood 4").await;
    assert_whole_flood(&settled(&m, &id).await, &turn, 4);
    let thread = bounded(m.switch_cli(&id, Provider::Codex, None, "switch")).await.unwrap();
    assert_eq!(thread.provider, Provider::Codex);
    send(&m, &id, NEXT).await;
    settled(&m, &id).await;

    let wire = f.wire("codex");
    let told: Vec<_> = wire.iter()
        .filter(|r| r["method"] == "turn/start")
        .map(|r| r["params"]["input"][0]["text"].as_str().unwrap())
        .collect();
    let [told] = told[..] else { panic!("expected one turn: {told:?}") };
    assert!(told.ends_with(&format!("\n\n{NEXT}")), "{told}");
    assert!(told.contains("[User]\nflood 4\n"), "{told}");
    assert!(told.contains(&format!("[Assistant]\n{ANSWER}\n")), "{told}");
    assert!(!told.contains(SUBAGENT_MARK), "{told}");
    bounded(m.shutdown()).await;
}
