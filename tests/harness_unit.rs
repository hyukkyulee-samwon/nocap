#[allow(dead_code)]
#[path = "../src/harness/mod.rs"]
mod harness;

use chat_protocol::*;
use harness::{HarnessManager, ReplayResult};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::time::timeout;
use uuid::Uuid;

/// The harness reads the app's session archive from the crate root. This one holds
/// what a test put in it.
mod sessions {
    use chat_protocol::Provider;
    use std::sync::Mutex;
    pub struct Summary {
        pub title: String,
        pub cwd: Option<String>,
        pub updated_at: chrono::DateTime<chrono::Utc>,
        pub message_count: usize,
        pub status: String,
        pub turn_completed: bool,
    }
    #[derive(Clone)]
    pub struct Message {
        pub role: String,
        pub text: String,
        pub timestamp: Option<String>,
    }
    pub struct Detail {
        pub summary: Summary,
        pub messages: Vec<Message>,
    }
    type Entry = (Provider, String, String, Vec<Message>);
    static ARCHIVE: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
    pub fn archive(provider: Provider, id: &str, title: &str, said: &[(&str, &str)]) {
        archive_timed(provider, id, title, &said.iter().map(|&(role, text)| (role, text, None)).collect::<Vec<_>>());
    }
    pub fn archive_timed(provider: Provider, id: &str, title: &str, said: &[(&str, &str, Option<&str>)]) {
        let messages = said.iter().map(|&(role, text, timestamp)| Message {
            role: role.into(), text: text.into(), timestamp: timestamp.map(str::to_owned),
        });
        let entry = (provider, id.into(), title.into(), messages.collect());
        ARCHIVE.lock().unwrap().push(entry);
    }
    pub fn get_session_summary(_provider: Provider, _id: &str) -> Option<Summary> {
        None
    }
    pub fn get_session_for_continuation(provider: Provider, id: &str) -> Option<Detail> {
        let archive = ARCHIVE.lock().unwrap();
        let (_, _, title, said) = archive.iter().find(|e| e.0 == provider && e.1 == id)?;
        Some(Detail {
            summary: Summary {
                title: title.clone(),
                cwd: Some("/past/project".into()),
                updated_at: chrono::DateTime::UNIX_EPOCH,
                message_count: said.len(),
                status: "recent".into(),
                turn_completed: true,
            },
            messages: said.clone(),
        })
    }
}
/// The notification queue the harness finds at the crate root.
mod notifier {
    use std::sync::Mutex;
    static SENT: Mutex<Vec<(String, String, String)>> = Mutex::new(Vec::new());
    pub fn enqueue_notification(title: &str, body: &str, action: &str) {
        let sent = (title.into(), body.into(), action.into());
        SENT.lock().unwrap().push(sent);
    }
    /// The title and body of every notification that opens `thread`.
    pub fn sent(thread: &str) -> Vec<(String, String)> {
        let action = format!("open_thread:{thread}");
        let sent = SENT.lock().unwrap();
        let about = sent.iter().filter(|n| n.2 == action);
        about.map(|n| (n.0.clone(), n.1.clone())).collect()
    }
}

// tempfile is not a direct dev-dependency. Atomically create a private fixture directory.
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("nocap-harness-{}", Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn install(&self, name: &str, body: &str) {
        let path = self.0.join(name);
        fs::write(&path, format!("#!/usr/bin/python3\n{PRELUDE}\n{body}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fn manager(&self) -> HarnessManager {
        HarnessManager::with_binaries(
            self.0.join("codex"),
            self.0.join("claude"),
            self.0.join("agy"),
        ).with_workspace_home(self.0.parent().unwrap().to_owned())
    }
    fn cwd(&self) -> Option<String> {
        Some(self.0.display().to_string())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // A debounced save can rename threads.json while remove_dir_all is walking the fixture.
        fs::remove_dir_all(&self.0).or_else(|e| match e.kind() {
            std::io::ErrorKind::DirectoryNotEmpty => fs::remove_dir_all(&self.0),
            _ => Err(e),
        }).unwrap();
    }
}
const PRELUDE: &str = r#"
import sys, json, os
from pathlib import Path
root = Path(__file__).resolve().parent
def emit(frame):
    print(json.dumps(frame, ensure_ascii=False), flush=True)
def record(frame):
    with (root / (Path(__file__).name + '.log')).open('a') as f:
        f.write(json.dumps(frame) + '\n')
def frames():
    for line in sys.stdin:
        v=json.loads(line)
        record(v)
        yield v
"#;
const CODEX: &str = r#"
assert sys.argv[1:] == ['app-server','--listen','stdio://']
(root/'owned.pid').write_text(str(os.getpid()))
t = 'thread-x'
turn = None
count = 0
initialized = False
def note(method, **params):
    emit(dict(method=method,params=dict(threadId=t,**params)))
def ask(key,method,**args):
    emit(dict(id=key,method=method,params=dict(threadId=t,turnId=turn,itemId='cmd',**args)))
def delta(text):
    note('item/agentMessage/delta', turnId=turn, itemId='msg', delta=text)
for r in frames():
    assert 'jsonrpc' not in r
    method = r.get('method')
    params = r.get('params', {})
    if method == 'initialize':
        assert r == dict(id=1,method='initialize',params=dict(clientInfo=dict(name='nocap',title='nocap',version='1.7.0'),capabilities=dict(experimentalApi=True)))
        emit(dict(id=1,result={}))
        continue
    if method == 'initialized':
        assert r == dict(method='initialized')
        initialized = True
        continue
    assert initialized
    if method == 'model/list':
        cursor = params.get('cursor')
        assert cursor in (None,'next')
        value = dict(id='m2' if cursor else 'opaque-id',model='' if cursor else 'm',displayName='Fixture',description='desc',isDefault=not cursor,
            defaultReasoningEffort='high',supportedReasoningEfforts=[dict(reasoningEffort='high',description='High')],
            serviceTiers=[dict(id='fast',name='Fast',description='tier')])
        emit(dict(id=r['id'],result=dict(data=[value],nextCursor=None if cursor else 'next')))
    elif method == 'thread/start' and params.get('ephemeral'):
        emit(dict(id=r['id'],result=dict(thread=dict(id='defaults'),model="default-model",reasoningEffort="medium",
            sandbox=dict(type="readOnly"),approvalPolicy="untrusted")))
    elif method == 'thread/unsubscribe':
        assert params['threadId'] in ('defaults', t)
        emit(dict(id=r['id'],result=dict(status="unsubscribed")))
    elif method in ('thread/start','thread/resume'):
        if method == 'thread/resume':
            assert params['threadId']==t
        emit(dict(id=r['id'],result=dict(thread=dict(id=t),model=params.get('model','m'))))
    elif method == 'turn/start':
        prompt=params['input'][0]['text']
        if prompt=='crash': os._exit(42)
        if prompt=='crash-pending':
            os._exit(43)
        count += 1
        turn=f'{os.getpid()}-{count}'
        emit(dict(id=r['id'],result=dict(turn=dict(id=turn,status='inProgress'))))
        note('turn/started',turn=dict(id=turn))
        if prompt=='hold': continue
        if prompt in ('item/permissions/requestApproval','item/tool/requestUserInput'):
            ask(turn,prompt)
            continue
        if prompt=='mcpServer/elicitation/request':
            emit(dict(id=turn,method=prompt,params=dict(threadId=t)))
            continue
        sys.stderr.buffer.write(b'x'*131072)
        sys.stderr.flush()
        delta('안녕')
        delta('하세요')
        note('item/reasoning/summaryTextDelta',turnId=turn,itemId='r',delta='생각')
        note('item/reasoning/textDelta',turnId=turn,itemId='r',delta=' 중')
        note('item/started',turnId=turn,item=dict(id='cmd',type='commandExecution',command='echo fixture'))
        note('item/commandExecution/outputDelta',turnId=turn,itemId='cmd',delta='output')
        note('item/completed',turnId=turn,item=dict(id='msg',type='agentMessage',text='안녕하세요!'))
        note('item/fileChange/patchUpdated',turnId=turn,itemId='file',changes=[dict(path='f',diff='+edit')])
        note('turn/plan/updated',turnId=turn,explanation='plan',plan=[dict(step='test',status='inProgress')])
        note('turn/diff/updated',turnId=turn,diff='+fixture')
        note('thread/tokenUsage/updated',turnId=turn,tokenUsage=dict(last=dict(inputTokens=10,cachedInputTokens=2,outputTokens=4,reasoningOutputTokens=1,totalTokens=14),modelContextWindow=100))
        ask('opaque-77','item/commandExecution/requestApproval',command='echo fixture')
    elif method == 'turn/steer':
        assert params['expectedTurnId']==turn
        if params['input'][0]['text']=='crash': os._exit(45)
        delta(params['input'][0]['text'])
        emit(dict(id=r['id'],result=dict(turnId=turn)))
    elif method == 'turn/interrupt':
        assert params==dict(threadId=t,turnId=turn)
        emit(dict(id=r['id'],result={}))
        note('turn/completed',turn=dict(id=turn,status='interrupted'))
    elif method == 'thread/compact/start':
        assert params==dict(threadId=t)
        emit(dict(id=r['id'],result={}))
        count += 1
        turn=f'{os.getpid()}-{count}'
        note('turn/started',turn=dict(id=turn))
        note('item/completed',turnId=turn,item=dict(id='compaction',type='contextCompaction'))
        note('thread/compacted',turnId=turn)
        note('model/rerouted',turnId=turn,fromModel='m',toModel='m-safe',reason='highRiskCyberActivity')
        note('thread/status/changed',status=dict(type='active',activeFlags=[]))
        note('warning',message='Heads up')
        emit(dict(method='configWarning',params=dict(summary='Bad config',details='unknown key')))
        note('turn/completed',turn=dict(id=turn,status='completed'))
    elif method == 'review/start':
        assert params['threadId']==t
        count += 1
        turn=f'{os.getpid()}-{count}'
        emit(dict(id=r['id'],result=dict(reviewThreadId=t,turn=dict(id=turn,status='inProgress'))))
    elif method == 'thread/fork':
        if (root/'nofork').exists():
            emit(dict(id=r['id'],error=dict(code=-32600,message='no rollout found for thread')))
            continue
        fork = 'fork-%d' % (len(list(root.glob('fork-*')))+1)
        (root/fork).write_text('')
        history=[dict(id='old',status='inProgress',items=[
            dict(type='userMessage',id='u1',content=[dict(type='text',text='earlier')]),
            dict(type='agentMessage',id='a1',text='partial',status='inProgress')])]
        emit(dict(id=r['id'],result=dict(thread=dict(id=fork,turns=history),model='m-fork')))
    elif method == 'mcpServerStatus/list':
        emit(dict(id=r['id'],result=dict(nextCursor=None,data=[
            dict(name='github',tools=dict(search={},open={}),authStatus='oAuth'),
            dict(name='files',tools=dict(read={}),authStatus='unsupported')])))
    elif method == 'skills/list':
        emit(dict(id=r['id'],result=dict(data=[dict(cwd=params.get('cwds',[None])[0],errors=[],skills=[
            dict(name='deploy',description='Ship it\nwith care',path='/skills/deploy/SKILL.md',enabled=True),
            dict(name='deploy-prod',description='Ship to prod',path='/skills/deploy-prod/SKILL.md',enabled=True),
            dict(name='retired',description='Old',path='/skills/retired/SKILL.md',enabled=False)])])))
    elif method == 'thread/name/set':
        emit(dict(id=r['id'],result={}))
    elif method is None:
        result=r['result']
        if r['id']==turn: continue
        if r['id']=='opaque-77':
            delta(result['decision'])
            ask(77,'item/commandExecution/requestApproval',command='again')
        elif r['id']==77:
            assert result==dict(decision='decline')
            ask(78,'item/fileChange/requestApproval')
        elif r['id']==78:
            assert result==dict(decision='acceptForSession')
            ask('perm','item/permissions/requestApproval',permissions=dict(network=dict(enabled=True)))
        elif r['id']=='perm':
            assert result==dict(permissions={})
            ask('input','item/tool/requestUserInput',questions=[dict(id='q',header='q',question='Choice?',options=None)])
        elif r['id']=='input':
            assert result==dict(answers=dict(q=dict(answers=['fixture'])))
            ask('cancel','item/commandExecution/requestApproval',command='cancelled')
            note('serverRequest/resolved',requestId='cancel')
            ask('expired','item/tool/requestUserInput',autoResolutionMs=50,questions=[])
        elif r['id']=='expired':
            assert result==dict(answers={})
            delta('done')
        else: raise AssertionError(r)
    else: raise AssertionError(r)
"#;
const CLAUDE: &str = r#"
if sys.argv[1:]==['--version']:
    print('fixture 1.0')
    sys.exit(0)
args=sys.argv[1:]
STRICT = True
for f,v in [('--input-format','stream-json'),('--output-format','stream-json'),('--permission-prompt-tool','stdio')]:
    assert args[args.index(f)+1]==v
assert '-p' in args and '--verbose' in args and '--include-partial-messages' in args
assert Path.cwd()==root
assert os.environ['LANG'] == os.environ['LC_ALL'] == 'en_US.UTF-8'
assert str(Path.home()/'.npm-global/bin') in os.environ['PATH'].split(':')
# Every optional value arrives as one `--flag=value` token.
assert not {'--model','--effort','--permission-mode','--allowedTools','--resume'} & set(args)
if '--effort=high' in args:
    assert '--resume=session-authoritative' in args and '--model=fable' in args
    # `default` is set over the control channel once the CLI is up, never as a flag.
    assert '--permission-mode=default' not in args
elif STRICT:
    for token in ['--model=opus','--effort=low','--permission-mode=plan','--allowedTools=Read','--resume=resume']:
        assert token in args
def stream(kind,**fields): emit(dict(type='stream_event',event=dict(type=kind,**fields),parent_tool_use_id=None))
def ask(n):
    emit(dict(type='control_request',request_id=n,request=dict(subtype='can_use_tool',tool_name='Read',tool_use_id='tool',input={'path':'fixture'})))
def result():
    emit(dict(type='result',subtype='success',is_error=False,result='안녕하세요!',usage=dict(input_tokens=6,output_tokens=2),total_cost_usd=0.01))
for r in frames():
    if r['type']=='control_request':
        req=r['request']
        if req['subtype']=='initialize':
            assert r==dict(type='control_request',request_id='c1',request=dict(subtype='initialize',hooks=None))
            emit(dict(type='system',subtype='init',session_id='session-authoritative',model='sonnet',slash_commands=['help']))
        if req['subtype']=='apply_flag_settings':
            # A CLI that cannot change effort in place. The harness relaunches it instead.
            emit(dict(type='control_response',response=dict(subtype='error',request_id=r['request_id'],error='Unsupported control request subtype: apply_flag_settings')))
            continue
        emit(dict(type='control_response',response=dict(subtype='success',request_id=r['request_id'],response={})))
        if req['subtype']=='interrupt': result()
    elif r['type']=='user':
        assert r['parent_tool_use_id'] is None and r['message']['role']=='user'
        if r['message']['content'][0]['text']=='hold': continue
        stream('message_start',message=dict(id='m1'))
        for idx,kind,text in [(0,'text','안녕'),(1,'thinking','추론')]:
            stream('content_block_start',index=idx,content_block={'type':kind,kind:''})
            stream('content_block_delta',index=idx,delta={'type':kind+'_delta',kind:text})
        stream('content_block_start',index=2,content_block=dict(type='tool_use',id='tool',name='Read',input={}))
        stream('content_block_delta',index=2,delta=dict(type='input_json_delta',partial_json='{}'))
        emit(dict(type='assistant',message=dict(id='m1',content=[dict(type='text',text='안녕하세요!'),
            dict(type='thinking',thinking='추론 완료'),dict(type='tool_use',id='tool',name='Read',input={})])))
        emit(dict(type='assistant',parent_tool_use_id='tool',message=dict(id='sub',content=[dict(type='tool_use',id='agent',name='Agent',input={})])))
        followup=dict(type='assistant',uuid='part2',parent_tool_use_id='tool',message=dict(id='sub',content=[dict(type='text',text='작업 완료')]))
        emit(followup)
        emit(followup)
        emit(dict(type='user',message=dict(role='user',content=[dict(type='tool_result',tool_use_id='tool',content='ok')])))
        emit(dict(type='rate_limit_event',rate_limit_info=dict(status='allowed_warning',utilization=0.4,resetsAt=1700000000)))
        ask('s1')
    elif r['type']=='control_response':
        resp=r['response']
        if resp['request_id']=='s1':
            assert resp['response']==dict(behavior='allow',updatedInput=dict(path='fixture'))
            ask('s2')
        elif resp['request_id']=='s2':
            assert resp['response']==dict(behavior='deny',message='User declined',interrupt=False)
            questions=[dict(header='Pick',question='Which?',multiSelect=True,options=[dict(label='A',description='First'),dict(label='B')])]
            emit(dict(type='control_request',request_id='question',request=dict(subtype='can_use_tool',tool_name='AskUserQuestion',input=dict(questions=questions,marker=7))))
        elif resp['request_id']=='question':
            assert resp['response']==dict(behavior='allow',updatedInput=dict(questions=questions,marker=7,answers={'Which?':'B, A'}))
            ask('to-cancel')
        elif resp['request_id']=='to-cancel':
            assert resp['response']==dict(behavior='deny',message='User cancelled',interrupt=True)
            ask('s3')
            emit(dict(type='control_cancel_request',request_id='s3'))
            result()
        else: raise AssertionError(resp)
    else: raise AssertionError(r)
"#;
const AGY: &str = r#"
assert sys.argv[1:]==['--input-format','stream-json','--output-format','stream-json','--model=fixture','--conversation=resume']
assert Path.cwd()==root
emit(dict(event='init',conversation_id='agy-authoritative',init=dict(model='fixture')))
for r in frames():
    assert r==dict(event='user',message=dict(content='hello'))
    for state,text in [('ACTIVE','안녕'),('DONE','하세요')]:
        emit(dict(event='step_update',step_update=dict(state=state,step_index=1,text_delta=text)))
    emit(dict(event='step_update',step_update=dict(state='DONE',step_index=2,tool_info=dict(name='Read',parameters={},output='ok'))))
    emit(dict(event='step_update',step_update=dict(state='DONE',step_index=3,subagent_info=dict(subagents=['fixture']))))
    emit(dict(event='result',result=dict(conversation_id='agy-authoritative',status='success',response='안녕하세요!',usage=dict(input_tokens=10,output_tokens=2,total_tokens=12))))
"#;

async fn until(
    m: &HarnessManager,
    id: &str,
    predicate: impl Fn(&ThreadSnapshot) -> bool,
) -> ThreadSnapshot {
    let mut rx = m.subscribe_thread(id).unwrap();
    timeout(Duration::from_secs(6), async {
        loop {
            let s = m.get_snapshot(id).unwrap();
            if predicate(&s) {
                return s;
            }
            rx.recv().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("fixture timed out: {:?}", m.get_snapshot(id)))
}
async fn next_approval(m: &HarnessManager, id: &str) -> ApprovalRequest {
    until(m, id, |s| !s.pending_approvals.is_empty())
        .await
        .pending_approvals
        .remove(0)
}
fn decision(a: &ApprovalRequest, d: &str) -> ApprovalResolution {
    ApprovalResolution {
        decision: d.into(),
        revision: Some(a.revision),
        updated_input: None,
        answers: None,
    }
}
fn log(f: &Fixture, name: &str) -> Vec<Value> {
    fs::read_to_string(f.0.join(format!("{name}.log")))
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}
async fn create(m: &HarnessManager, f: &Fixture, p: Provider) -> String {
    m.create_thread(p, f.cwd(), None, None, None, "create")
        .await
        .unwrap()
        .thread_id
}

#[tokio::test]
async fn finder_path_and_home_workspace() {
    // Only change the environment of a dedicated test process.
    if std::env::var_os("NOCAP_FINDER_FIXTURE").is_none() {
        let fixture = Fixture::new();
        for (dir, name, body) in [
            (".bun/bin", "codex", CODEX),
            (
                ".npm-global/bin",
                "claude",
                "assert sys.argv[1:]==['--version']; print('fixture')",
            ),
            (".local/bin", "agy", ""),
        ] {
            fs::create_dir_all(fixture.0.join(dir)).unwrap();
            fixture.install(&format!("{dir}/{name}"), body);
        }
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "finder_path_and_home_workspace"])
            .env("HOME", &fixture.0)
            .current_dir(&fixture.0)
            .env("NOCAP_FINDER_FIXTURE", "1")
            .env("PATH", "/usr/bin:/bin")
            .status()
            .unwrap();
        assert!(result.success());
        return;
    }
    let m = HarnessManager::new();
    let skills = dirs::home_dir().unwrap().join(".codex/skills/fixture");
    fs::create_dir_all(&skills).unwrap();
    fs::write(skills.join("SKILL.md"), "---\nname: fixture-from-home\n---").unwrap();
    let caps = m.probe_capabilities().await;
    assert!(caps.iter().all(|c| c.available));
    assert!(caps[0].slash_commands.iter().any(|name| name == "$fixture-from-home"));
    assert!(caps[0]
        .slash_command_entries
        .iter()
        .any(|cmd| cmd.name == "fixture-from-home" && cmd.trigger == "$"));
    let info = harness::commands::discover_commands(Provider::Codex, None, &[]);
    assert!(info.iter().any(|cmd| cmd.name == "fixture-from-home" && cmd.trigger == "$"));
    let remote = m.with_remote_scope(true, false);
    let home = dirs::home_dir().unwrap();
    std::os::unix::fs::symlink(&home, home.join("home-link")).unwrap();
    // A device that names no folder gets a workspace of its own. It is never the
    // daemon's working directory, which the app launcher sets to `Contents/Resources`.
    let implicit = PathBuf::from(harness::resolve_cwd(None, true).unwrap().unwrap());
    assert!(implicit.is_absolute() && implicit.is_dir());
    assert_ne!(implicit, std::env::current_dir().unwrap().canonicalize().unwrap());
    assert_eq!(implicit, home.canonicalize().unwrap().join("nocap-workspace"));
    assert_eq!(harness::resolve_cwd(None, false).unwrap(), None);
    for name in [".ssh", ".gnupg", ".aws", ".config", ".codex", ".claude", ".cloudflared", "Library", "Projects"] {
        fs::create_dir_all(home.join(name)).unwrap();
    }
    std::os::unix::fs::symlink(home.join(".ssh"), home.join("Projects/alias")).unwrap();
    for approvals in [false, true] {
        let device = m.with_remote_scope(true, approvals);
        for cwd in [
            "/",
            "~",
            home.to_str().unwrap(),
            home.parent().unwrap().to_str().unwrap(),
            "~/.bun/..",
            "~/home-link",
            "~/.ssh", "~/.gnupg", "~/.aws", "~/.config", "~/.codex", "~/.claude",
            "~/.cloudflared", "~/Library", "~/Projects/alias", "/usr/bin",
        ] {
            let err = device
                .create_thread(
                    Provider::Codex,
                    Some(cwd.into()),
                    None,
                    None,
                    None,
                    "blocked",
                )
                .await
                .unwrap_err();
            assert_eq!(err, "remote_cwd_not_allowed", "{cwd}");
        }
    }
    let err = remote
        .create_thread(
            Provider::Codex,
            Some("~/missing".into()),
            None,
            None,
            None,
            "invalid",
        )
        .await
        .unwrap_err();
    // A wire code, not an English sentence with a Mac path in it.
    assert_eq!(err, "cwd_not_found");
    let t = remote
        .create_thread(
            Provider::Codex,
            Some("~/Projects".into()),
            None,
            None,
            None,
            "create",
        )
        .await
        .unwrap();
    assert!(t.remote_shared);
    assert_eq!(
        PathBuf::from(t.cwd.unwrap()),
        home.join("Projects").canonicalize().unwrap()
    );
    m.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_stream_controls_approval_and_wire_settings() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    let m = f.manager();
    let caps = m.probe_capabilities().await;
    assert_eq!(caps[0].models.len(), 2);
    let model = &caps[0].models[0];
    assert!(caps[0].supports_steer);
    assert!(model.is_default);
    assert_eq!(model.id, "m");
    assert_eq!(caps[0].models[1].id, "m2");
    assert_eq!(model.display_name, "Fixture");
    assert_eq!(model.default_effort.as_deref(), Some("high"));
    assert_eq!(model.supported_efforts, ["high"]);
    assert_eq!(model.service_tiers[0].name, "Fast");
    let settings = ProviderSettings::Codex(CodexSettings {
        model: Some("m".into()),
        service_tier: Some("fast".into()),
        effort: Some("high".into()),
        approval_policy: Some("on-request".into()),
        sandbox_mode: Some("workspace-write".into()),
        api_credit_account_id: None,
    });
    let t = m
        .create_thread(
            Provider::Codex,
            f.cwd(),
            None,
            Some(settings),
            None,
            "create",
        )
        .await
        .unwrap();
    let id = &t.thread_id;
    let (first, duplicate) = tokio::join!(
        m.send_turn(id, "hello", None, "send"),
        m.send_turn(id, "hello", None, "send")
    );
    let turn = first.unwrap();
    assert_eq!(turn, duplicate.unwrap());
    let a = next_approval(&m, id).await;
    let snap = m.get_snapshot(id).unwrap();
    assert_eq!(snap.latest_diff.as_deref(), Some("+fixture"));
    assert_eq!(snap.latest_plan[0].step, "test");
    assert_eq!(snap.token_usage.unwrap().total_tokens, 14);
    assert!(
        snap.items
            .iter()
            .any(|i| i.id == "msg" && i.text == "안녕하세요!")
    );
    assert!(
        snap.items
            .iter()
            .any(|i| i.id == "r" && i.text == "생각 중")
    );
    assert!(
        snap.items
            .iter()
            .any(|i| i.kind == ChatItemKind::Command && i.text == "output")
    );
    assert!(
        snap.items
            .iter()
            .any(|i| i.kind == ChatItemKind::FileChange && i.diff.as_deref() == Some("+edit"))
    );
    assert_eq!(m.stderr_bytes(id).unwrap(), 65536);
    let remote = m.with_remote_scope(true, true);
    assert!(m.set_remote_shared(id, false).is_ok());
    assert!(remote.list_threads().is_empty());
    assert!(remote.get_snapshot(id).is_none());
    assert!(remote.subscribe_thread(id).is_none());
    assert!(matches!(
        remote.replay_since(id, None, 0),
        ReplayResult::NotFound
    ));
    assert!(
        remote
            .send_turn(id, "hold", None, "private-send")
            .await
            .is_err()
    );
    assert!(
        remote
            .steer_turn(id, &turn.turn_id, "x", "private-steer")
            .await
            .is_err()
    );
    assert!(
        remote
            .interrupt_turn(id, None, "private-stop")
            .await
            .is_err()
    );
    assert!(
        remote
            .update_settings(id, t.settings.clone())
            .await
            .is_err()
    );
    assert!(
        remote
            .resolve_approval(&a.approval_id, decision(&a, "accept"))
            .is_err()
    );
    assert!(remote.set_remote_shared(id, true).is_err());
    m.set_remote_shared(id, true).unwrap();
    let accept = decision(&a, "accept");
    let mut stale = accept.clone();
    stale.revision = Some(a.revision + 1);
    assert!(m.resolve_approval(&a.approval_id, stale).is_err());
    m.resolve_approval(&a.approval_id, accept.clone()).unwrap();
    assert!(m.resolve_approval(&a.approval_id, accept).is_err());
    for (kind, d) in [
        (ApprovalKind::CommandExecution, "decline"),
        (ApprovalKind::FileChange, "accept_session"),
        (ApprovalKind::Permissions, "decline"),
        (ApprovalKind::UserInput, "accept"),
    ] {
        let a = next_approval(&m, id).await;
        assert_eq!(a.kind, kind);
        let mut res = decision(&a, d);
        if kind == ApprovalKind::Permissions {
            let mut invalid = decision(&a, "accept");
            invalid.updated_input = Some(json!({"fileSystem":{"write":["/fixture"]}}));
            assert!(m.resolve_approval(&a.approval_id, invalid).is_err());
        }
        if kind == ApprovalKind::UserInput {
            res.answers = Some([("q".into(), vec!["fixture".into()])].into());
        }
        m.resolve_approval(&a.approval_id, res).unwrap();
    }
    until(&m, id, |s| s.items.iter().any(|i| i.text.ends_with("done"))).await;
    let ReplayResult::Events(history) = m.replay_since(id, None, 0) else {
        panic!()
    };
    for a in history.iter().filter_map(|event| match &event.payload {
        HarnessEventPayload::ApprovalOpened { approval } => Some(approval),
        _ => None,
    }) {
        assert!(
            m.resolve_approval(&a.approval_id, decision(a, "accept"))
                .is_err()
        );
    }
    assert!(
        m.steer_turn(id, "stale", "steered", "invalid")
            .await
            .is_err()
    );
    m.steer_turn(id, &turn.turn_id, "steered", "steer")
        .await
        .unwrap();
    m.interrupt_turn(id, Some(&turn.turn_id), "stop")
        .await
        .unwrap();
    until(&m, id, |s| s.thread.status == ThreadRunStatus::Idle).await;
    let frames = log(&f, "codex");
    let params =
        |method: &str| frames.iter().find(|r| r["method"] == method).unwrap()["params"].clone();
    assert_eq!(
        frames
            .iter()
            .filter(|r| r["method"] == "turn/start")
            .count(),
        1
    );
    assert_eq!(
        params("thread/start"),
        json!({"cwd":f.cwd(),"sandbox":"workspace-write","approvalsReviewer":"user","model":"m","serviceTier":"fast","approvalPolicy":"on-request","config":{"model_reasoning_effort":"high"}})
    );
    assert_eq!(
        params("turn/start"),
        json!({"cwd":f.cwd(),"threadId":id,"approvalsReviewer":"user","model":"m","effort":"high","serviceTier":"fast","approvalPolicy":"on-request","input":[{"type":"text","text":"hello"}]})
    );
    m.update_settings(id, ProviderSettings::default_for(Provider::Codex))
        .await
        .unwrap();
    assert_eq!(m.get_snapshot(id).unwrap().thread.model, None);
    m.send_turn(id, "hold", None, "auto").await.unwrap();
    assert_eq!(m.get_snapshot(id).unwrap().thread.model.as_deref(), Some("default-model"));
    let frames = log(&f, "codex");
    let auto = &frames
        .iter()
        .rfind(|r| r["method"] == "turn/start")
        .unwrap()["params"];
    assert_eq!(auto.get("serviceTier"), Some(&Value::Null));
    assert_eq!(auto["sandboxPolicy"], json!({"type":"readOnly"}));
    assert_eq!(auto["approvalPolicy"], "untrusted");
    assert_eq!(auto["model"], "default-model");
    assert_eq!(auto["effort"], "medium");
    m.reset_codex_runtime().await;
    m.interrupt_turn(id, None, "drain-old").await.unwrap();
    until(&m, id, |s| s.thread.status == ThreadRunStatus::Idle).await;
    m.send_turn(id, "hold", None, "fresh-process")
        .await
        .unwrap();
    assert_eq!(
        log(&f, "codex")
            .iter()
            .filter(|r| r["method"] == "initialize")
            .count(),
        2
    );
    m.interrupt_turn(id, None, "finish").await.unwrap();
    until(&m, id, |s| s.thread.status == ThreadRunStatus::Idle).await;
    m.reset_codex_runtime().await;
    assert!(m.stderr_bytes(id).is_err());
    m.shutdown().await;
}

#[tokio::test]
async fn long_turn_alerts_follow_the_same_switch_on_desktop_and_phone() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("rollouts")).unwrap();
    let m = switching(&f);
    let id = create(&m, &f, Provider::Codex).await;
    for (turn, enabled, count) in [("muted", false, 0), ("on", true, 1), ("off", false, 1)] {
        m.mobile_alerts().set_session_done_enabled(enabled);
        m.publish_event(&id, Some(turn), HarnessEventPayload::TurnStarted { turn_id: turn.into(), model: None });
        m.elapse_long_turn(&id);
        m.publish_event(&id, Some(turn), HarnessEventPayload::TurnCompleted { turn_id: turn.into(), status: "completed".into(), error: None });
        assert_eq!(notifier::sent(&id).len(), count);
        assert_eq!(m.mobile_alerts().recent_alerts(10).len(), count);
    }
    m.shutdown().await;
}

#[tokio::test]
async fn codex_resolves_the_default_once_after_a_pin_is_cleared() {
    for restart in [true, false] {
        let f = Fixture::new();
        let path = f.0.join("threads.json");
        let mut m = switching(&f).with_persistence(&path);
        let id = create(&m, &f, Provider::Codex).await;
        let pin = ProviderSettings::Codex(CodexSettings { model: Some("pinned".into()), ..Default::default() });
        m.update_settings(&id, pin).await.unwrap();
        if restart { say(&m, &id, "pinned ask").await; }
        m.update_settings(&id, ProviderSettings::default_for(Provider::Codex)).await.unwrap();
        if restart {
            m.shutdown().await;
            m = f.manager().with_persistence(&path);
        }
        assert_eq!(m.get_snapshot(&id).unwrap().thread.model, None);
        let first = say(&m, &id, "back").await;
        assert_eq!(first.thread.model.as_deref(), Some("default-model"));
        say(&m, &id, "again").await;
        let frames = log(&f, "codex");
        let turns: Vec<_> = frames.iter().filter(|r| r["method"] == "turn/start").map(|r| &r["params"]).collect();
        if restart {
            assert_eq!(turns[0]["model"], "pinned");
            assert!(frames.iter().any(|r| r["method"] == "thread/resume" && r["params"]["threadId"] == id));
        }
        assert_eq!(turns[turns.len() - 2]["model"], "default-model");
        assert!(turns.last().unwrap().get("model").is_none());
        assert_eq!(frames.iter().filter(|r| r["method"] == "thread/start" && r["params"]["ephemeral"] == true).count(), 1);
        m.shutdown().await;
    }
}

#[tokio::test]
async fn clearing_effort_uses_the_resumed_codex_models_default() {
    let f = Fixture::new();
    f.install("codex", &CODEX_ECHO.replace("model='default-model'",
        "model=params.get('model','default-model'),reasoningEffort='low' if params.get('model') == 'm' else 'medium'"));
    let m = f.manager();
    let id = m.create_thread(Provider::Codex, f.cwd(), Some("cx-1".into()), None, None, "resume").await.unwrap().thread_id;
    let pin = ProviderSettings::Codex(CodexSettings { effort: Some("high".into()), ..Default::default() });
    m.update_settings(&id, pin).await.unwrap();
    say(&m, &id, "first").await;
    m.update_settings(&id, ProviderSettings::default_for(Provider::Codex)).await.unwrap();
    say(&m, &id, "next").await;
    let frames = log(&f, "codex");
    let turn = frames.iter().rfind(|r| r["method"] == "turn/start").unwrap();
    assert_eq!(turn["params"]["effort"], "low");
    assert!(turn["params"].get("model").is_none());
    m.shutdown().await;
}

#[tokio::test]
async fn codex_requires_a_reported_default_only_to_remove_an_applied_pin() {
    let f = Fixture::new();
    f.install("codex", &CODEX_ECHO.replace(",model='default-model'", ""));
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    let pin = ProviderSettings::Codex(CodexSettings { model: Some("pinned".into()), ..Default::default() });
    m.update_settings(&id, pin.clone()).await.unwrap();
    m.update_settings(&id, ProviderSettings::default_for(Provider::Codex)).await.unwrap();
    say(&m, &id, "first ask").await;
    let frames = log(&f, "codex");
    assert!(frames.iter().find(|r| r["method"] == "turn/start").unwrap()["params"].get("model").is_none());
    m.update_settings(&id, pin).await.unwrap();
    say(&m, &id, "pinned ask").await;
    m.update_settings(&id, ProviderSettings::default_for(Provider::Codex)).await.unwrap();
    assert_eq!(m.send_turn(&id, "back", None, "back").await.unwrap_err(), "Codex did not resolve model");
    m.shutdown().await;
}

#[tokio::test]
async fn codex_cancel_replies_before_interrupting_only_the_requesting_turn() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    let phone = m.with_remote_scope(true, true);
    for (method, result) in [
        ("item/permissions/requestApproval", json!({"permissions":{}})),
        ("item/tool/requestUserInput", json!({"answers":{}})),
        ("mcpServer/elicitation/request", json!({"action":"cancel"})),
    ] {
        let turn = m.send_turn(&id, method, None, method).await.unwrap().turn_id;
        let a = next_approval(&m, &id).await;
        let alert = m.mobile_alerts().recent_alerts(1).pop().unwrap();
        assert!(phone.alert_visible(&alert));
        let client = if a.kind == ApprovalKind::UserInput { &phone } else { &m };
        client.resolve_approval(&a.approval_id, decision(&a, "cancel")).unwrap();
        assert!(!phone.alert_visible(&alert));
        until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
        assert_eq!(completion(&m, &id, &turn).0, "interrupted");
        let frames = log(&f, "codex");
        let [reply, stop] = frames.last_chunk::<2>().unwrap();
        assert_eq!(reply, &json!({"id":turn,"result":result}));
        assert_eq!(stop["method"], "turn/interrupt");
        assert_eq!(stop["params"], json!({"threadId":id,"turnId":turn}));
    }

    let late = m.send_turn(&id, "item/tool/requestUserInput", None, "late").await.unwrap().turn_id;
    let a = next_approval(&m, &id).await;
    m.resolve_approval(&a.approval_id, decision(&a, "cancel")).unwrap();
    // The next turn starts before the asynchronous reply is written.
    m.publish_event(&id, Some("next"), HarnessEventPayload::TurnStarted { turn_id: "next".into(), model: None });
    logged(&f, "codex", |r| r["id"] == late).await;
    m.run_thread_command(&id, "skills", None).await.unwrap();
    assert_eq!(m.get_snapshot(&id).unwrap().thread.active_turn_id.as_deref(), Some("next"));
    assert_eq!(log(&f, "codex").iter().filter(|r| r["method"] == "turn/interrupt").count(), 3);
    m.shutdown().await;
}

#[tokio::test]
async fn codex_generation_fails_pending_and_resumes_after_eof() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    let turn = m.send_turn(&id, "hello", None, "send").await.unwrap();
    let a = next_approval(&m, &id).await;
    assert!(
        timeout(
            Duration::from_secs(2),
            m.steer_turn(&id, &turn.turn_id, "crash", "crash")
        )
        .await
        .unwrap()
        .is_err()
    );
    until(&m, &id, |s| {
        s.thread.status == ThreadRunStatus::Error && s.pending_approvals.is_empty()
    })
    .await;
    assert!(
        m.resolve_approval(&a.approval_id, decision(&a, "accept"))
            .is_err()
    );
    for (idx, mode, wire) in [
        (0, "read-only", "readOnly"),
        (1, "danger-full-access", "dangerFullAccess"),
    ] {
        let settings = ProviderSettings::Codex(CodexSettings {
            sandbox_mode: Some(mode.into()),
            ..Default::default()
        });
        m.send_turn(&id, "hold", Some(settings), &format!("hold{idx}"))
            .await
            .unwrap();
        m.interrupt_turn(&id, None, &format!("stop{idx}"))
            .await
            .unwrap();
        until(&m, &id, |s| s.thread.status == ThreadRunStatus::Idle).await;
        let frames = log(&f, "codex");
        assert_eq!(
            frames
                .iter()
                .rfind(|r| r["method"] == "turn/start")
                .unwrap()["params"]["sandboxPolicy"]["type"],
            wire
        );
    }
    let frames = log(&f, "codex");
    assert_eq!(
        frames
            .iter()
            .filter(|r| r["method"] == "initialize")
            .count(),
        2
    );
    assert_eq!(
        frames
            .iter()
            .filter(|r| r["method"] == "thread/resume")
            .count(),
        1
    );
    m.shutdown().await;
}

#[tokio::test]
async fn claude_native_blocks_and_permissions() {
    let f = Fixture::new();
    f.install("claude", CLAUDE);
    let m = f.manager();
    let s = ClaudeSettings {
        model: Some("opus".into()),
        effort: Some("low".into()),
        permission_mode: Some("plan".into()),
        allowed_tools: vec!["Read".into()],
        api_credit_account_id: None,
    };
    let t = m
        .create_thread(
            Provider::Claude,
            f.cwd(),
            Some("resume".into()),
            Some(ProviderSettings::Claude(s.clone())),
            Some("hello".into()),
            "create",
        )
        .await
        .unwrap();
    let id = &t.thread_id;
    let a = next_approval(&m, id).await;
    let caps = m.probe_capabilities().await;
    assert!(caps[1].slash_commands.iter().any(|cmd| cmd == "help"));
    // Codex answers beside a thread in an ephemeral fork. The other two have `/btw`.
    let offers = |cap: &ProviderCapabilities, name: &str| {
        cap.slash_commands.iter().any(|cmd| cmd == name)
    };
    let listed = |cap: &ProviderCapabilities, name: &str| {
        cap.slash_command_entries.iter().any(|cmd| cmd.name == name)
    };
    assert!(offers(&caps[0], "side") && !offers(&caps[0], "btw"));
    assert!(listed(&caps[0], "side") && !listed(&caps[0], "btw"));
    for cap in &caps[1..] {
        assert!(offers(cap, "btw") && !offers(cap, "side"), "{:?}", cap.provider);
    }
    assert!(listed(&caps[1], "btw") && listed(&caps[1], "help"));
    assert!(caps[0].slash_command_entries.iter().all(|cmd| !cmd.source.is_empty()));
    assert_eq!(m.live_commands(Provider::Claude), ["help"]);
    assert_eq!(caps[1].models.len(), 4);
    let snap = m.get_snapshot(id).unwrap();
    assert_eq!(snap.thread.model.as_deref(), Some("sonnet"));
    assert_eq!(snap.rate_limit.unwrap().status, "allowed_warning");
    let messages: Vec<_> = snap
        .items
        .iter()
        .filter(|i| i.kind == ChatItemKind::Message && i.role == ChatRole::Assistant)
        .collect();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].text, "안녕하세요!");
    assert_eq!(messages[1].text, "작업 완료");
    assert!(
        snap.items
            .iter()
            .any(|i| i.kind == ChatItemKind::Reasoning && i.text == "추론 완료")
    );
    assert!(snap.items.iter().any(
        |i| i.kind == ChatItemKind::Subagent && i.parent_tool_use_id.as_deref() == Some("tool")
    ));
    assert!(
        snap.items
            .iter()
            .any(|i| i.id == "tool" && i.metadata["tool_result"]["content"] == "ok")
    );
    let mut d = decision(&a, "accept");
    d.updated_input = Some(json!({"path":"changed"}));
    m.resolve_approval(&a.approval_id, d).unwrap();
    let a = next_approval(&m, id).await;
    m.resolve_approval(&a.approval_id, decision(&a, "decline"))
        .unwrap();
    let a = next_approval(&m, id).await;
    assert_eq!(a.kind, ApprovalKind::UserInput);
    let q = &a.questions[0];
    assert_eq!(
        (&*q.question, &*q.header, &*q.options[0].label),
        ("Which?", "Pick", "A")
    );
    assert!(q.multi_select);
    let mut d = decision(&a, "accept");
    assert!(m.resolve_approval(&a.approval_id, d.clone()).is_err());
    d.answers = Some([("forged key".into(), vec!["B".into()])].into());
    assert!(m.resolve_approval(&a.approval_id, d.clone()).is_err());
    d.answers = Some([(q.id.clone(), vec!["B".into(), "A".into()])].into());
    d.updated_input = Some(json!({"questions": [], "marker": 8}));
    m.resolve_approval(&a.approval_id, d).unwrap();
    let a = next_approval(&m, id).await;
    m.resolve_approval(&a.approval_id, decision(&a, "cancel"))
        .unwrap();
    let s1 = until(&m, id, |s| s.thread.status == ThreadRunStatus::Idle).await;
    assert_eq!(s1.token_usage.unwrap().total_cost_usd, Some(0.01));
    let settings = ClaudeSettings {
        model: Some("fable".into()),
        permission_mode: Some("default".into()),
        ..s
    };
    m.update_settings(id, ProviderSettings::Claude(settings.clone()))
        .await
        .unwrap();
    m.send_turn(id, "hold", None, "next").await.unwrap();
    m.interrupt_turn(id, None, "stop").await.unwrap();
    until(&m, id, |s| s.thread.status == ThreadRunStatus::Idle).await;
    let changed = ProviderSettings::Claude(ClaudeSettings {
        effort: Some("high".into()),
        ..settings
    });
    m.update_settings(id, changed).await.unwrap();
    m.send_turn(id, "hold", None, "resumed").await.unwrap();
    m.interrupt_turn(id, None, "stop-resumed").await.unwrap();
    until(&m, id, |s| s.thread.status == ThreadRunStatus::Idle).await;
    let frames = log(&f, "claude");
    for name in ["set_model", "set_permission_mode", "interrupt"] {
        assert!(frames.iter().any(|r| r["request"]["subtype"] == name));
    }
    // Effort is tried in place first. This CLI refused, so it was relaunched with the flag.
    let live_effort = frames
        .iter()
        .find(|r| r["request"]["subtype"] == "apply_flag_settings")
        .unwrap();
    assert_eq!(live_effort["request"]["settings"], json!({"effortLevel":"high"}));
    let launches = |frames: &[Value]| {
        let asked = frames.iter().filter(|r| r["request"]["subtype"] == "initialize");
        asked.count()
    };
    assert_eq!(launches(&frames), 2);
    assert!(frames.iter().all(|r| r["response"]["request_id"] != "s3"));
    m.shutdown().await;
}

#[tokio::test]
async fn agy_official_pipe_and_missing_cli() {
    let f = Fixture::new();
    let m = f.manager();
    let caps = m.probe_capabilities().await;
    assert!(!caps[2].available && !caps[2].supports_steer);
    assert_eq!(caps[2].surface, HarnessSurface::NativeFocusOnly);
    assert_eq!(caps[2].unavailable_reason.as_deref(), Some("cli_missing"));
    assert_eq!(
        caps[2].install_hint.as_deref(),
        Some("Install Antigravity CLI (`agy`) or use Focus Antigravity App.")
    );
    f.install("agy", AGY);
    assert_eq!(m.probe_capabilities().await, caps);
    let agy = &m.probe_capabilities_fresh().await[2];
    assert!(agy.available && agy.supports_steer);
    let t = m
        .create_thread(
            Provider::Antigravity,
            f.cwd(),
            Some("resume".into()),
            Some(ProviderSettings::Antigravity(AntigravitySettings {
                model: Some("fixture".into()),
                ..Default::default()
            })),
            None,
            "create",
        )
        .await
        .unwrap();
    let id = &t.thread_id;
    for cmd in ["first", "second"] {
        let turn = m.send_turn(id, "hello", None, cmd).await.unwrap();
        let snap = until(&m, id, |s| s.thread.status == ThreadRunStatus::Idle).await;
        let items: Vec<_> = snap
            .items
            .iter()
            .filter(|i| i.turn_id.as_ref() == Some(&turn.turn_id))
            .collect();
        let messages: Vec<_> = items
            .iter()
            .filter(|i| i.role == ChatRole::Assistant && i.kind == ChatItemKind::Message)
            .collect();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].text, "안녕하세요");
        assert_eq!(messages[1].text, "안녕하세요!");
        assert_eq!(messages[1].id, format!("{}:final:message", turn.turn_id));
        assert!(items.iter().any(|i| i.kind == ChatItemKind::Subagent));
        assert!(items.iter().any(|i| i.kind == ChatItemKind::ToolCall));
        assert_eq!(snap.token_usage.unwrap().total_tokens, 12);
        let ReplayResult::Events(events) = m.replay_since(id, Some(&t.epoch), 0) else {
            panic!()
        };
        assert_eq!(
            events
                .iter()
                .filter(|e| e.turn_id.as_ref() == Some(&turn.turn_id)
                    && matches!(e.payload, HarnessEventPayload::TextDelta { .. }))
                .count(),
            2
        );
    }
    m.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_ring_receipts_and_ordered_live_delivery() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    let m = f.manager();
    let (a, b) = tokio::join!(
        m.create_thread(Provider::Codex, f.cwd(), None, None, None, "create"),
        m.create_thread(Provider::Codex, f.cwd(), None, None, None, "create")
    );
    let t = a.unwrap();
    assert_eq!(b.unwrap(), t);
    let id = &t.thread_id;
    assert_eq!(
        log(&f, "codex")
            .iter()
            .filter(|r| r["method"] == "thread/start")
            .count(),
        1
    );
    let mut rx = m.subscribe_thread(id).unwrap();
    let mut workers = vec![];
    for _ in 0..4 {
        let m = m.clone();
        let id = id.clone();
        workers.push(tokio::spawn(async move {
            for _ in 0..200 {
                m.publish_event(
                    &id,
                    None,
                    HarnessEventPayload::DiffUpdated {
                        diff: "test".into(),
                    },
                );
            }
        }));
    }
    for w in workers {
        w.await.unwrap();
    }
    for seq in t.last_seq + 1..=t.last_seq + 800 {
        assert_eq!(rx.recv().await.unwrap().seq, seq);
    }
    for _ in 0..1500 {
        m.publish_event(
            id,
            None,
            HarnessEventPayload::DiffUpdated {
                diff: "test".into(),
            },
        );
    }
    let seq = m.get_snapshot(id).unwrap().seq;
    let ReplayResult::HistoryExpired {
        earliest_seq,
        epoch,
    } = m.replay_since(id, Some(&t.epoch), 0)
    else {
        panic!()
    };
    assert_eq!(earliest_seq, seq - 2047);
    assert_eq!(epoch, t.epoch);
    assert!(matches!(
        m.replay_since(id, Some("old"), seq),
        ReplayResult::HistoryExpired { .. }
    ));
    let ReplayResult::Events(events) = m.replay_since(id, Some(&epoch), earliest_seq - 1) else {
        panic!()
    };
    assert_eq!(events.len(), 2048);
    assert_eq!(events.last().unwrap().seq, seq);
    assert!(matches!(
        m.replay_since("unknown", None, 0),
        ReplayResult::NotFound
    ));
    m.shutdown().await;
}

// Exercise the real HTTP upgrade and socket handler without opening a network port.
struct MemoryListener(Option<tokio::io::DuplexStream>);
impl axum::serve::Listener for MemoryListener {
    type Io = tokio::io::DuplexStream;
    type Addr = ();
    async fn accept(&mut self) -> (Self::Io, ()) {
        if let Some(stream) = self.0.take() {
            (stream, ())
        } else {
            std::future::pending().await
        }
    }
    fn local_addr(&self) -> std::io::Result<()> {
        Ok(())
    }
}
type Client = tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>;
async fn ws_send(ws: &mut Client, v: Value) {
    use futures_util::SinkExt;
    let frame = tokio_tungstenite::tungstenite::Message::Text(v.to_string().into());
    ws.send(frame).await.unwrap();
}
/// The next message. A phone also gets a note whenever its list of chats has changed, which can come in between at any time.
async fn ws_recv(ws: &mut Client) -> Value {
    use futures_util::StreamExt;
    loop {
        let msg = timeout(Duration::from_secs(4), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let msg: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        if msg["op"] != "threads_changed" {
            return msg;
        }
    }
}
/// Serve one socket through the real upgrade. `device` is `None` for the desktop.
async fn ws_connect(
    m: &HarnessManager,
    device: impl Fn() -> Option<harness::ws::WsDevice> + Clone + Send + Sync + 'static,
) -> (Client, tokio::task::JoinHandle<()>) {
    use axum::{Router, extract::WebSocketUpgrade, routing::get};
    let manager = m.clone();
    let route = get(move |upgrade: WebSocketUpgrade| {
        let (m, device) = (manager.clone(), device());
        async move {
            upgrade.on_upgrade(move |ws| harness::ws::handle_harness_ws(ws, m, vec![], device))
        }
    });
    let (c, s) = tokio::io::duplex(8192);
    let server = tokio::spawn(async move {
        axum::serve(MemoryListener(Some(s)), Router::new().route("/", route))
            .await
            .unwrap();
    });
    let (ws, _) = tokio_tungstenite::client_async("ws://fixture/", c)
        .await
        .unwrap();
    (ws, server)
}

#[tokio::test]
async fn websocket_cursor_permissions_and_revocation() {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    use {ws_recv as recv, ws_send as send};
    let f = Fixture::new();
    f.install(
        "codex",
        &CODEX.replace(
            "cursor = params.get('cursor')",
            r#"import time
        while not (root/'continue-probe').exists(): time.sleep(.01)
        cursor = params.get('cursor')"#,
        ),
    );
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    let turn = m.send_turn(&id, "hold", None, "s").await.unwrap();
    m.set_remote_shared(&id, false).unwrap();
    let (revoke, _) = tokio::sync::broadcast::channel(4);
    let tx = revoke.clone();
    // The desktop can edit a device's scopes while its socket is open.
    let write = Arc::new(AtomicBool::new(false));
    let granted = write.clone();
    let (mut ws, server) = ws_connect(&m, move || {
        let granted = granted.clone();
        Some(harness::ws::WsDevice {
            id: "device".into(),
            revocations: tx.subscribe(),
            scope: Box::new(move || {
                Some(harness::RemoteScope {
                    write: granted.load(Ordering::SeqCst),
                    approvals: false,
                })
            }),
        })
    })
    .await;
    let hello = recv(&mut ws).await;
    assert_eq!(hello["op"], "hello");
    assert_eq!(hello["threads"], json!([]));
    assert_eq!(hello["capabilities"], json!([]));
    send(
        &mut ws,
        json!({"op":"subscribe","targets":[{"thread_id":id,"after_seq":0}]}),
    )
    .await;
    assert_eq!(recv(&mut ws).await["code"], "thread_not_found");
    m.set_remote_shared(&id, true).unwrap();
    fs::write(f.0.join("continue-probe"), []).unwrap();
    let refreshed = recv(&mut ws).await;
    assert_eq!(refreshed["op"], "hello");
    assert_eq!(refreshed["threads"][0]["thread_id"], id);
    assert_eq!(refreshed["capabilities"][0]["available"], true);
    send(
        &mut ws,
        json!({"op":"subscribe","targets":[{"thread_id":id,"epoch":"expired","after_seq":0}]}),
    )
    .await;
    assert_eq!(recv(&mut ws).await["op"], "history_expired");
    let snap = recv(&mut ws).await;
    assert_eq!(snap["op"], "snapshot");
    m.publish_event(
        &id,
        None,
        HarnessEventPayload::DiffUpdated {
            diff: "live".into(),
        },
    );
    assert_eq!(
        recv(&mut ws).await["event"]["seq"].as_u64(),
        snap["snapshot"]["seq"].as_u64().map(|s| s + 1)
    );
    send(&mut ws, json!({"op":"unsubscribe","thread_ids":[id]})).await;
    send(
        &mut ws,
        json!({"op":"interrupt_turn","command_id":"deny","thread_id":id}),
    )
    .await;
    assert_eq!(recv(&mut ws).await["error"], "permission_denied");
    send(&mut ws,json!({"op":"resolve_approval","command_id":"deny2","approval_id":"fixture","resolution":{"decision":"accept"}})).await;
    assert_eq!(recv(&mut ws).await["error"], "permission_denied");
    // Granting the write scope reaches the open socket with its very next command...
    write.store(true, Ordering::SeqCst);
    let steer = |command: &str| json!({"op":"steer_turn","command_id":command,"thread_id":id,"expected_turn_id":"stale","prompt":"x"});
    send(&mut ws, steer("granted")).await;
    assert_eq!(recv(&mut ws).await["error"], "turn_mismatch");
    // ...but write alone does not buy an agent that nobody has to approve.
    send(&mut ws, json!({"op":"create_thread","command_id":"escalate","provider":"claude","initial_prompt":"run it",
        "settings":{"provider":"claude","permission_mode":"bypassPermissions"}})).await;
    assert_eq!(recv(&mut ws).await["error"], "approval_scope_required");
    send(&mut ws, json!({"op":"update_settings","command_id":"loosen","thread_id":id,
        "settings":{"provider":"codex","approval_policy":"never","sandbox_mode":"danger-full-access"}})).await;
    assert_eq!(recv(&mut ws).await["error"], "approval_scope_required");
    // Withdrawing the scope is just as immediate.
    write.store(false, Ordering::SeqCst);
    send(&mut ws, steer("withdrawn")).await;
    assert_eq!(recv(&mut ws).await["error"], "permission_denied");
    send(&mut ws,json!({"op":"subscribe","targets":[{"thread_id":id,"epoch":snap["snapshot"]["epoch"],"after_seq":snap["snapshot"]["seq"]}]})).await;
    assert_eq!(recv(&mut ws).await["event"]["payload"]["diff"], "live");
    m.set_remote_shared(&id, false).unwrap();
    m.publish_event(
        &id,
        None,
        HarnessEventPayload::DiffUpdated {
            diff: "private".into(),
        },
    );
    // The live subscription is told that its thread went away, in words a person can read.
    let gone = |id: &str| json!({"op":"error","thread_id":id,"code":"thread_not_found","message":"Thread not found or no longer shared"});
    assert_eq!(recv(&mut ws).await, gone(&id));
    send(
        &mut ws,
        json!({"op":"subscribe","targets":[{"thread_id":id,"after_seq":0}]}),
    )
    .await;
    assert_eq!(recv(&mut ws).await, gone(&id));
    send(
        &mut ws,
        json!({"op":"subscribe","targets":[{"thread_id":"x".repeat(129),"after_seq":0}]}),
    )
    .await;
    assert_eq!(recv(&mut ws).await, gone(&"x".repeat(129)));
    revoke.send("another".into()).unwrap();
    send(&mut ws, json!({"op":"ping","ts":42})).await;
    assert_eq!(recv(&mut ws).await, json!({"op":"pong","ts":42}));
    revoke.send("device".into()).unwrap();
    // The client tells "pair again" from "reconnect" by this close code.
    let Some(Ok(Message::Close(Some(close)))) =
        timeout(Duration::from_secs(1), ws.next()).await.unwrap()
    else {
        panic!("expected a close frame that names the revocation");
    };
    assert_eq!(u16::from(close.code), 4401);
    assert_eq!(close.reason.as_str(), "auth_revoked");
    assert_eq!(
        m.get_snapshot(&id).unwrap().thread.active_turn_id,
        Some(turn.turn_id)
    );
    server.abort();
    m.shutdown().await;
}

#[tokio::test]
async fn last_handle_drop_reaps_the_owned_child() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    let other = m.clone();
    drop(m);
    other.send_turn(&id, "hold", None, "owned").await.unwrap();
    let pid = fs::read_to_string(f.0.join("owned.pid")).unwrap();
    drop(other);

    // Check only the PID reported by this fixture, including the zombie interval.
    let status = tokio::process::Command::new("/usr/bin/python3")
        .args([
            "-c",
            r#"
import os, sys, time
pid = int(sys.argv[1])
for _ in range(200):
    try: os.kill(pid,0)
    except ProcessLookupError: sys.exit(0)
    time.sleep(0.01)
sys.exit(1)
"#,
            &pid,
        ])
        .status()
        .await
        .unwrap();
    assert!(status.success());
}

/// The Claude fixture without the argv expectations of the first scenario. It records
/// its argv and PID, fails a turn on `boom`, and ends an interrupted turn the awkward
/// way: an error result that arrives before the interrupt is acknowledged.
fn claude_fixture() -> String {
    CLAUDE
        .replace(
            "STRICT = True",
            "STRICT = False\n(root/'claude.argv').write_text(json.dumps(args))\n(root/'claude.pid').write_text(str(os.getpid()))",
        )
        .replace(
            "        emit(dict(type='control_response',response=dict(subtype='success',request_id=r['request_id'],response={})))\n        if req['subtype']=='interrupt': result()",
            "        if req['subtype']=='interrupt':\n            emit(dict(type='result',subtype='error_during_execution',is_error=True,usage=dict(input_tokens=1,output_tokens=1)))\n        emit(dict(type='control_response',response=dict(subtype='success',request_id=r['request_id'],response={})))",
        )
        .replace(
            "        if r['message']['content'][0]['text']=='hold': continue",
            "        if r['message']['content'][0]['text']=='hold': continue\n        if r['message']['content'][0]['text']=='boom':\n            emit(dict(type='result',subtype='error_during_execution',is_error=True,errors=['boom happened'],usage=dict(input_tokens=1,output_tokens=1)))\n            continue",
        )
}
const AGY_LOOSE: &str = r#"
import time
if sys.argv[1:] == ['models']:
    print('fixture-v2    Fixture V2')
    sys.exit(0)
with (root/'agy.argv').open('a') as launches:
    launches.write(json.dumps(sys.argv[1:]) + '\n')
if (root/'agy.fail').exists():
    sys.stderr.write('agy: not logged in, run `agy login`\n')
    sys.exit(3)
if (root/'agy.late').exists():
    emit(dict(event='init',init=dict(model='fixture')))
    time.sleep(0.2)
    sys.exit(0)
emit(dict(event='init',conversation_id='agy-authoritative',init=dict(model='fixture')))
for r in frames():
    text = r['message']['content']
    if text == 'hold': continue
    if text == 'crash':
        sys.stderr.write('fatal: synthetic-cookie=private-fixture\n')
        sys.stderr.flush()
        os._exit(2)
    emit(dict(event='result',result=dict(status='canceled' if text == 'cancel' else 'success',response='ok')))
"#;
async fn exited(pid: &str) {
    timeout(Duration::from_secs(3), async {
        while std::process::Command::new("/bin/kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the CLI process is still running");
}
fn completion(m: &HarnessManager, id: &str, turn: &str) -> (String, Option<String>) {
    let ReplayResult::Events(events) = m.replay_since(id, None, 0) else {
        panic!()
    };
    events
        .into_iter()
        .find_map(|e| match e.payload {
            HarnessEventPayload::TurnCompleted {
                turn_id,
                status,
                error,
            } if turn_id == turn => Some((status, error)),
            _ => None,
        })
        .expect("the turn never completed")
}
fn claude(mode: Option<&str>, tools: &[&str]) -> ProviderSettings {
    ProviderSettings::Claude(ClaudeSettings {
        permission_mode: mode.map(String::from),
        allowed_tools: tools.iter().map(|t| t.to_string()).collect(),
        ..Default::default()
    })
}
fn codex(policy: Option<&str>, sandbox: Option<&str>) -> ProviderSettings {
    ProviderSettings::Codex(CodexSettings {
        approval_policy: policy.map(String::from),
        sandbox_mode: sandbox.map(String::from),
        ..Default::default()
    })
}

// P0-1: the write scope must not be a way around the approvals scope.
#[tokio::test]
async fn write_scope_alone_cannot_arrange_unattended_execution() {
    let f = Fixture::new();
    // Each fresh CLI in this test creates a distinct native conversation.
    f.install(
        "claude",
        &claude_fixture().replace(
            "session_id='session-authoritative'",
            "session_id=str(os.getpid())",
        ),
    );
    f.install("codex", CODEX);
    let m = f.manager();
    let writer = m.with_remote_scope(true, false);
    let unattended = [
        claude(Some("bypassPermissions"), &[]),
        claude(Some("acceptEdits"), &[]),
        claude(Some("auto"), &[]),
        claude(Some("dontAsk"), &[]),
        claude(Some("a-mode-added-later"), &[]),
        claude(None, &["Bash"]),
        claude(Some("plan"), &["Bash(rm:*)"]),
        codex(Some("never"), None),
        codex(None, Some("danger-full-access")),
        codex(Some("never"), Some("danger-full-access")),
        codex(Some("on-request"), Some("danger-full-access")),
        codex(Some("a-policy-added-later"), None),
    ];
    for (i, settings) in unattended.iter().enumerate() {
        let refused = writer
            .create_thread(
                settings.provider(),
                f.cwd(),
                None,
                Some(settings.clone()),
                Some("run it".into()),
                &format!("create-{i}"),
            )
            .await;
        assert_eq!(
            refused.unwrap_err(),
            "approval_scope_required",
            "{settings:?}"
        );
    }
    // Refused before any CLI was started.
    assert!(m.list_threads().is_empty());
    assert!(!f.0.join("claude.argv").exists() && !f.0.join("codex.log").exists());
    // A device without the write scope changes nothing, whatever else it holds.
    for handle in [m.remote_only(), m.with_remote_scope(false, true)] {
        let refused = handle
            .create_thread(Provider::Claude, f.cwd(), None, None, None, "read-only")
            .await;
        assert_eq!(refused.unwrap_err(), "permission_denied");
    }

    // Attended settings stay available to a write-only device.
    let own = writer
        .create_thread(
            Provider::Claude,
            f.cwd(),
            None,
            Some(claude(Some("plan"), &[])),
            None,
            "plan",
        )
        .await
        .unwrap();
    let id = &own.thread_id;
    for (i, settings) in [
        claude(Some("bypassPermissions"), &[]),
        claude(Some("default"), &[]),
        claude(None, &[]),
        claude(Some("plan"), &["Read"]),
    ]
    .iter()
    .enumerate()
    {
        let refused = writer.update_settings(id, settings.clone()).await;
        assert_eq!(
            refused.unwrap_err(),
            "approval_scope_required",
            "{settings:?}"
        );
        let refused = writer
            .send_turn(id, "hold", Some(settings.clone()), &format!("turn-{i}"))
            .await;
        assert_eq!(
            refused.unwrap_err(),
            "approval_scope_required",
            "{settings:?}"
        );
    }
    let snap = m.get_snapshot(id).unwrap();
    assert_eq!(snap.thread.settings, claude(Some("plan"), &[]));
    assert!(snap.thread.active_turn_id.is_none());
    assert!(
        !log(&f, "claude")
            .iter()
            .any(|r| r["request"]["subtype"] == "set_permission_mode")
    );

    // The same holds on a thread the desktop created and shared.
    let shared = m
        .create_thread(Provider::Claude, f.cwd(), None, None, None, "desktop")
        .await
        .unwrap();
    let id = &shared.thread_id;
    let bypass = claude(Some("bypassPermissions"), &[]);
    assert_eq!(
        writer.update_settings(id, bypass.clone()).await.unwrap_err(),
        "approval_scope_required"
    );
    // Tightening is always allowed, and an unset model keeps the one the CLI reported.
    let tightened = writer
        .update_settings(id, claude(Some("plan"), &[]))
        .await
        .unwrap();
    assert_eq!(tightened.model.as_deref(), Some("sonnet"));
    // A device holding the approvals scope and the desktop owner are not restricted.
    m.with_remote_scope(true, true)
        .update_settings(id, claude(Some("acceptEdits"), &[]))
        .await
        .unwrap();
    m.update_settings(id, bypass.clone()).await.unwrap();
    assert_eq!(
        writer
            .send_turn(id, "hold", None, "owner-bypass")
            .await
            .unwrap_err(),
        "approval_scope_required"
    );
    // The writer can explicitly tighten the thread before sending a new turn.
    writer
        .update_settings(id, claude(Some("default"), &[]))
        .await
        .unwrap();
    assert_eq!(
        writer.update_settings(id, bypass).await.unwrap_err(),
        "approval_scope_required"
    );

    let cx = writer
        .create_thread(
            Provider::Codex,
            f.cwd(),
            None,
            Some(codex(Some("on-request"), Some("workspace-write"))),
            None,
            "codex",
        )
        .await
        .unwrap();
    for (i, settings) in [
        codex(Some("never"), Some("workspace-write")),
        codex(Some("on-request"), Some("danger-full-access")),
        codex(Some("on-failure"), Some("workspace-write")),
    ]
    .iter()
    .enumerate()
    {
        let refused = writer
            .send_turn(&cx.thread_id, "hold", Some(settings.clone()), &format!("cx-{i}"))
            .await;
        assert_eq!(
            refused.unwrap_err(),
            "approval_scope_required",
            "{settings:?}"
        );
    }
    assert!(!log(&f, "codex").iter().any(|r| r["method"] == "turn/start"));
    writer
        .update_settings(&cx.thread_id, codex(Some("untrusted"), Some("read-only")))
        .await
        .unwrap();
    // Answering an approval is the approvals scope itself.
    let accept = ApprovalResolution {
        decision: "accept".into(),
        answers: None,
        updated_input: None,
        revision: Some(1),
    };
    assert_eq!(
        writer.resolve_approval("any", accept).unwrap_err(),
        "permission_denied"
    );
    m.shutdown().await;
}

#[tokio::test]
async fn downgrade_blocks_send_and_steer_on_an_unattended_thread() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    let m = f.manager();
    let device = m.with_remote_scope(true, true);
    let writer = m.with_remote_scope(true, false);
    let attended = codex(Some("on-request"), Some("workspace-write"));
    let thread = device
        .create_thread(
            Provider::Codex,
            f.cwd(),
            None,
            Some(codex(Some("never"), Some("danger-full-access"))),
            None,
            "create",
        )
        .await
        .unwrap();
    let id = &thread.thread_id;
    for (cmd, settings) in [
        ("send", None),
        ("send-with-settings", Some(attended.clone())),
    ] {
        assert_eq!(
            writer
                .send_turn(id, "hold", settings, cmd)
                .await
                .unwrap_err(),
            "approval_scope_required"
        );
    }
    assert!(!log(&f, "codex").iter().any(|r| r["method"] == "turn/start"));

    let turn = device
        .send_turn(id, "hold", None, "authorized")
        .await
        .unwrap();
    assert_eq!(
        writer
            .steer_turn(id, &turn.turn_id, "more", "steer")
            .await
            .unwrap_err(),
        "approval_scope_required"
    );
    writer.update_settings(id, attended).await.unwrap();
    assert_eq!(
        writer
            .steer_turn(id, &turn.turn_id, "more", "after-update")
            .await
            .unwrap_err(),
        "approval_scope_required"
    );
    assert!(!log(&f, "codex").iter().any(|r| r["method"] == "turn/steer"));
    writer
        .interrupt_turn(id, Some(&turn.turn_id), "stop")
        .await
        .unwrap();
    until(&m, id, |s| s.thread.active_turn_id.is_none()).await;
    let safe = writer.send_turn(id, "hold", None, "safe").await.unwrap();
    writer
        .steer_turn(id, &safe.turn_id, "more", "safe-steer")
        .await
        .unwrap();
    m.shutdown().await;
}

#[tokio::test]
async fn write_only_device_pins_settings_before_provider_execution() {
    for (provider, expected) in [
        (Provider::Claude, claude(Some("default"), &[])),
        (
            Provider::Codex,
            codex(Some("on-request"), Some("workspace-write")),
        ),
        (
            Provider::Antigravity,
            ProviderSettings::Antigravity(AntigravitySettings {
                mode: Some("plan".into()),
                ..Default::default()
            }),
        ),
    ] {
        let f = Fixture::new();
        f.install("claude", &claude_fixture());
        f.install("codex", CODEX);
        f.install("agy", AGY_LOOSE);
        let m = f.manager();
        let writer = m.with_remote_scope(true, false);
        let t = writer
            .create_thread(provider, f.cwd(), None, None, None, "create")
            .await
            .unwrap();
        assert_eq!(t.settings, expected);
        let pinned_live = || {
            let frames = log(&f, "claude");
            let pins = frames.iter().filter(|r| {
                r["request"]["subtype"] == "set_permission_mode" && r["request"]["mode"] == "default"
            });
            pins.count()
        };
        match provider {
            Provider::Claude => {
                // `default` is never a launch flag. The CLI is put in it before the
                // thread is handed out, so no turn runs in whatever it is configured for.
                let argv = fs::read_to_string(f.0.join("claude.argv")).unwrap();
                assert!(!argv.contains("--permission-mode"), "{argv}");
                assert_eq!(pinned_live(), 1);
            }
            Provider::Antigravity => {
                let argv: Vec<String> =
                    serde_json::from_str(&fs::read_to_string(f.0.join("agy.argv")).unwrap())
                        .unwrap();
                assert!(argv.iter().any(|arg| arg == "--mode=plan"));
            }
            Provider::Codex => {
                let frames = log(&f, "codex");
                let params = &frames
                    .iter()
                    .find(|r| r["method"] == "thread/start")
                    .unwrap()["params"];
                assert_eq!(params["approvalPolicy"], "on-request");
                assert_eq!(params["sandbox"], "workspace-write");
            }
        }
        let id = &t.thread_id;
        let unset = ProviderSettings::default_for(provider);
        let update = writer.update_settings(id, unset.clone()).await.unwrap();
        assert_eq!(update.settings, expected);
        m.close_thread(id).await.unwrap();
        // A thread created by the desktop may still have inherited settings.
        let shared = m
            .create_thread(provider, f.cwd(), None, None, None, "desktop")
            .await
            .unwrap();
        assert_eq!(shared.settings, unset);
        let id = &shared.thread_id;
        writer.send_turn(id, "hold", None, "send").await.unwrap();
        assert_eq!(m.get_snapshot(id).unwrap().thread.settings, expected);
        match provider {
            // The desktop's thread launched unpinned, so this pin is the turn's own.
            Provider::Claude => assert_eq!(pinned_live(), 2),
            Provider::Codex => {
                let frames = log(&f, "codex");
                let params =
                    &frames.iter().find(|r| r["method"] == "turn/start").unwrap()["params"];
                assert_eq!(params["approvalPolicy"], "on-request");
                assert_eq!(params["sandboxPolicy"]["type"], "workspaceWrite");
            }
            Provider::Antigravity => {
                let launches = fs::read_to_string(f.0.join("agy.argv")).unwrap();
                let argv: Vec<String> =
                    serde_json::from_str(launches.lines().last().unwrap()).unwrap();
                assert!(argv.iter().any(|arg| arg == "--mode=plan"));
            }
        }
        m.shutdown().await;
    }
}

// P0-2: a session ID or a setting must never reach a CLI as a flag of its own.
#[tokio::test]
async fn resume_ids_and_settings_cannot_become_cli_flags() {
    let f = Fixture::new();
    f.install("claude", &claude_fixture());
    let m = f.manager();
    let long = "x".repeat(129);
    let hostile = [
        "--dangerously-skip-permissions",
        "--continue",
        "-c",
        "",
        " id",
        "a b",
        "a\nb",
        "a/b",
        "a=b",
        "세션",
        long.as_str(),
    ];
    for provider in [Provider::Claude, Provider::Antigravity, Provider::Codex] {
        for (i, id) in hostile.iter().enumerate() {
            let refused = m
                .create_thread(
                    provider,
                    f.cwd(),
                    Some(id.to_string()),
                    None,
                    None,
                    &format!("{provider:?}-{i}"),
                )
                .await;
            assert_eq!(refused.unwrap_err(), "invalid_resume_id", "{id:?}");
        }
    }
    let flag = Some("--dangerously-skip-permissions".to_string());
    let hostile = [
        ClaudeSettings {
            model: flag.clone(),
            ..Default::default()
        },
        ClaudeSettings {
            model: Some("opus --dangerously-skip-permissions".into()),
            ..Default::default()
        },
        ClaudeSettings {
            model: Some(String::new()),
            ..Default::default()
        },
        ClaudeSettings {
            effort: flag.clone(),
            ..Default::default()
        },
        ClaudeSettings {
            permission_mode: Some("plan\n--dangerously-skip-permissions".into()),
            ..Default::default()
        },
        ClaudeSettings {
            allowed_tools: vec!["--add-dir=/".into()],
            ..Default::default()
        },
    ];
    for (i, settings) in hostile.iter().enumerate() {
        let refused = m
            .create_thread(
                Provider::Claude,
                f.cwd(),
                None,
                Some(ProviderSettings::Claude(settings.clone())),
                None,
                &format!("settings-{i}"),
            )
            .await;
        assert_eq!(refused.unwrap_err(), "invalid_settings", "{settings:?}");
    }
    let agy = ProviderSettings::Antigravity(AntigravitySettings {
        model: flag.clone(),
        ..Default::default()
    });
    let refused = m
        .create_thread(Provider::Antigravity, f.cwd(), None, Some(agy), None, "agy")
        .await;
    assert_eq!(refused.unwrap_err(), "invalid_settings");
    // Nothing above started a CLI.
    assert!(!f.0.join("claude.argv").exists());
    assert!(m.list_threads().is_empty());

    let settings = ClaudeSettings {
        model: Some("claude-fable-5-2[1m]".into()),
        effort: Some("low".into()),
        permission_mode: Some("plan".into()),
        allowed_tools: vec!["Bash(git diff:*)".into(), "Read".into()],
        api_credit_account_id: None,
    };
    let t = m
        .create_thread(
            Provider::Claude,
            f.cwd(),
            Some("0199a2b4-7c1e:rollout_1.v2".into()),
            Some(ProviderSettings::Claude(settings)),
            None,
            "valid",
        )
        .await
        .unwrap();
    let argv: Vec<String> =
        serde_json::from_str(&fs::read_to_string(f.0.join("claude.argv")).unwrap()).unwrap();
    for token in [
        "--resume=0199a2b4-7c1e:rollout_1.v2",
        "--model=claude-fable-5-2[1m]",
        "--effort=low",
        "--permission-mode=plan",
        "--allowedTools=Bash(git diff:*),Read",
    ] {
        assert!(argv.iter().any(|arg| arg == token), "{token} in {argv:?}");
    }
    // Every value is glued to its flag. None is an argument on its own.
    for flag in [
        "--resume",
        "--model",
        "--effort",
        "--permission-mode",
        "--allowedTools",
    ] {
        assert!(!argv.iter().any(|arg| arg == flag), "{flag} in {argv:?}");
    }
    // A later settings change is held to the same rule.
    let hostile = ProviderSettings::Claude(ClaudeSettings {
        model: flag,
        ..Default::default()
    });
    assert_eq!(
        m.update_settings(&t.thread_id, hostile).await.unwrap_err(),
        "invalid_settings"
    );
    m.shutdown().await;
}

// P1-4: the result of an interrupted turn can overtake the interrupt's acknowledgement
// and can carry an error subtype. Neither may turn "stopped" into "failed".
#[tokio::test]
async fn claude_interrupt_is_recorded_as_interrupted_not_failed() {
    let f = Fixture::new();
    f.install("claude", &claude_fixture());
    let m = f.manager();
    let id = create(&m, &f, Provider::Claude).await;
    let turn = m.send_turn(&id, "hold", None, "hold").await.unwrap();
    m.interrupt_turn(&id, Some(&turn.turn_id), "stop")
        .await
        .unwrap();
    let snap = until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
    assert_eq!(snap.thread.status, ThreadRunStatus::Idle);
    assert_eq!(snap.thread.last_error, None);
    assert_eq!(
        completion(&m, &id, &turn.turn_id),
        ("interrupted".into(), None)
    );
    // The stop was announced before the request went out, so the reader could not miss it.
    let ReplayResult::Events(events) = m.replay_since(&id, None, 0) else {
        panic!()
    };
    let position = |wanted: fn(&HarnessEventPayload) -> bool| {
        events.iter().position(|e| wanted(&e.payload)).unwrap()
    };
    let stopping = position(|p| {
        matches!(p, HarnessEventPayload::ThreadUpdated { thread }
            if thread.status == ThreadRunStatus::Stopping)
    });
    let completed = position(|p| matches!(p, HarnessEventPayload::TurnCompleted { .. }));
    assert!(stopping < completed);

    // A turn that fails by itself still fails, and says why instead of "null".
    let failed = m.send_turn(&id, "boom", None, "boom").await.unwrap();
    let snap = until(&m, &id, |s| s.thread.status == ThreadRunStatus::Error).await;
    assert_eq!(snap.thread.last_error.as_deref(), Some("boom happened"));
    assert_eq!(
        completion(&m, &id, &failed.turn_id),
        ("failed".into(), Some("boom happened".into()))
    );
    m.shutdown().await;
}

// P1-5: an idle CLI process is released, and a thread can be closed for good.
#[tokio::test]
async fn idle_cli_processes_are_reaped_and_threads_can_be_closed() {
    let f = Fixture::new();
    f.install("claude", &claude_fixture());
    let m = f.manager();
    let id = create(&m, &f, Provider::Claude).await;
    let pid = || fs::read_to_string(f.0.join("claude.pid")).unwrap();
    let first = pid();
    assert_eq!(m.reap_idle(Duration::from_secs(3600)), 0);
    assert_eq!(m.reap_idle(Duration::ZERO), 1);
    exited(&first).await;
    // The thread and its transcript stay, and the next turn brings the CLI back on
    // the session the old process reported.
    assert_eq!(m.list_threads().len(), 1);
    assert_eq!(
        m.get_snapshot(&id).unwrap().thread.native_resume_id.as_deref(),
        Some("session-authoritative")
    );
    m.send_turn(&id, "hold", None, "after-reap").await.unwrap();
    let argv = fs::read_to_string(f.0.join("claude.argv")).unwrap();
    assert!(argv.contains(r#""--resume=session-authoritative""#), "{argv}");
    let second = pid();
    assert_ne!(first, second);
    // A thread with a running turn is never reaped.
    assert_eq!(m.reap_idle(Duration::ZERO), 0);

    // A device closes only what is shared with it, and only with the write scope.
    m.set_remote_shared(&id, false).unwrap();
    let close = async |write| m.with_remote_scope(write, true).close_thread(&id).await;
    assert_eq!(close(true).await.unwrap_err(), "thread_not_found");
    assert_eq!(close(false).await.unwrap_err(), "permission_denied");
    let mut rx = m.subscribe_thread(&id).unwrap();
    m.close_thread(&id).await.unwrap();
    exited(&second).await;
    assert!(m.list_threads().is_empty() && m.get_snapshot(&id).is_none());
    timeout(Duration::from_secs(2), async {
        use tokio::sync::broadcast::error::RecvError;
        while !matches!(rx.recv().await, Err(RecvError::Closed)) {}
    })
    .await
    .expect("subscribers were not told the thread is gone");
    assert_eq!(m.close_thread(&id).await.unwrap_err(), "thread_not_found");
    assert_eq!(
        m.send_turn(&id, "hold", None, "closed").await.unwrap_err(),
        "thread_not_found"
    );
    m.shutdown().await;
}

#[tokio::test]
async fn concurrent_resumes_share_one_writer_per_provider() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    f.install("claude", &claude_fixture());
    f.install("agy", AGY_LOOSE);
    let m = f.manager();
    for (provider, native) in [
        (Provider::Codex, "thread-x"),
        (Provider::Claude, "session-authoritative"),
        (Provider::Antigravity, "agy-authoritative"),
    ] {
        let open = async |command: String| {
            m.create_thread(provider, f.cwd(), Some(native.into()), None, None, &command)
                .await
        };
        let first = format!("{provider:?}-first");
        let second = format!("{provider:?}-second");
        let (a, b) = tokio::join!(open(first), open(second));
        let (Ok(thread), Err(error)) = (if a.is_ok() { (a, b) } else { (b, a) }) else {
            panic!("expected one writer for {provider:?}");
        };
        assert_eq!(thread.native_resume_id.as_deref(), Some(native));
        assert_eq!(error, "thread_already_open");
        m.close_thread(&thread.thread_id).await.unwrap();
        let reopened = open(format!("{provider:?}-reopen")).await.unwrap();
        assert_eq!(reopened.native_resume_id.as_deref(), Some(native));
    }
    m.shutdown().await;
}

#[tokio::test]
async fn codex_steer_withdraws_every_pending_approval_before_the_native_steer() {
    let f = Fixture::new();
    let script = CODEX.replace("if prompt=='hold': continue", r#"
        if prompt=='hold':
            ask('first','item/commandExecution/requestApproval',command='first')
            ask('second','item/commandExecution/requestApproval',command='second')
            continue"#).replace("if r['id']=='opaque-77':", r#"
        if r['id'] in ('first','second'):
            assert result == dict(decision='decline')
        elif r['id']=='opaque-77':"#);
    f.install("codex", &script);
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    let turn = m.send_turn(&id, "hold", None, "send").await.unwrap().turn_id;
    let paused = until(&m, &id, |s| s.pending_approvals.len() == 2).await;
    assert_eq!(m.steer_turn(&id, "stale", "wrong", "stale").await.unwrap_err(), "turn_mismatch");
    assert_eq!(m.get_snapshot(&id).unwrap().pending_approvals.len(), 2);
    m.steer_turn(&id, &turn, "redirect", "steer").await.unwrap();
    let running = m.get_snapshot(&id).unwrap();
    assert_eq!(running.thread.active_turn_id.as_ref(), Some(&turn));
    assert_eq!(running.thread.status, ThreadRunStatus::Running);
    assert!(running.pending_approvals.is_empty());
    let wire = log(&f, "codex");
    let steer = wire.iter().position(|v| v["method"] == "turn/steer").unwrap();
    for key in ["first", "second"] {
        assert!(wire[..steer].iter().any(|v| v["id"] == key && v["result"]["decision"] == "decline"));
    }
    let ReplayResult::Events(events) = m.replay_since(&id, None, 0) else { panic!() };
    for a in paused.pending_approvals {
        assert!(events.iter().any(|e| matches!(&e.payload, HarnessEventPayload::ApprovalResolved { approval_id, decision }
            if approval_id == &a.approval_id && decision == "cancel")));
    }
    m.shutdown().await;
}

#[tokio::test]
async fn antigravity_stream_steer_resumes_each_generation_and_stop_ends_the_turn() {
    let f = Fixture::new();
    f.install("agy", r#"
record(dict(argv=sys.argv[1:], pid=os.getpid()))
emit(dict(event='init',conversation_id='native'))
for r in frames():
    text = r['message']['content']
    emit(dict(event='step_update',step_update=dict(step_type='agent_response',step_index=0,text_delta='answer')))
    emit(dict(event='step_update',step_update=dict(step_type='tool',step_index=1,
        tool_info=dict(name='read_file',output=text))))
    if text=='complete':
        emit(dict(event='result',result=dict(status='success',response='answer')))
"#);
    let m = f.manager();
    let settings = ProviderSettings::Antigravity(AntigravitySettings { effort: Some("low".into()), ..Default::default() });
    let id = m.create_thread(Provider::Antigravity, f.cwd(), None, Some(settings), None, "create").await.unwrap().thread_id;
    for last in ["complete", "stop"] {
        let turn = m.send_turn(&id, "first", None, last).await.unwrap().turn_id;
        let wait = |text: &'static str| {
            let turn = turn.clone();
            until(&m, &id, move |s| s.items.iter().any(|i| i.turn_id.as_ref() == Some(&turn)
                && i.kind == ChatItemKind::ToolCall && i.text == text))
        };
        wait("first").await;
        m.steer_turn(&id, &turn, last, &format!("redirect-{last}")).await.unwrap();
        wait(last).await;
        if last == "stop" {
            m.interrupt_turn(&id, Some(&turn), "interrupt").await.unwrap();
        }
        let done = until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
        let items: Vec<_> = done.items.iter().filter(|i| i.turn_id.as_ref() == Some(&turn)).collect();
        assert_eq!(items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(),
            ["first", "answer", "first", last, "answer", last]);
        assert_eq!(items[3].role, ChatRole::User);
        assert_ne!(items[1].id, items[4].id);
        assert_ne!(items[2].id, items[5].id);
        assert_eq!(completion(&m, &id, &turn).0, if last == "stop" { "interrupted" } else { "completed" });
    }
    let wire = log(&f, "agy");
    let launches: Vec<_> = wire.iter().filter(|v| v.get("argv").is_some()).collect();
    assert_eq!(launches.len(), 3);
    for pair in launches.windows(2) {
        assert_ne!(pair[0]["pid"], pair[1]["pid"]);
        for arg in ["--conversation=native", "--effort=low"] {
            assert!(pair[1]["argv"].as_array().unwrap().iter().any(|v| v == arg));
        }
    }
    m.shutdown().await;
}

#[tokio::test]
async fn antigravity_stream_steers_before_native_id_keep_one_turn_until_the_last_result() {
    let f = Fixture::new();
    f.install("agy", r#"
emit(dict(event='init'))
for r in frames():
    text = r['message']['content']
    if text=='first':
        emit(dict(event='step_update',step_update=dict(step_index=0,text_delta='one')))
    if text=='third':
        emit(dict(event='init',conversation_id='late'))
        for answer, following in [('one','two'),('two','three'),('three',None)]:
            emit(dict(event='result',result=dict(status='success',response=answer)))
            if following:
                emit(dict(event='step_update',step_update=dict(step_index=0,text_delta=following)))
"#);
    let m = f.manager();
    let id = create(&m, &f, Provider::Antigravity).await;
    let turn = m.send_turn(&id, "first", None, "send").await.unwrap().turn_id;
    until(&m, &id, |s| s.items.iter().any(|i| i.text == "one")).await;
    for input in ["second", "third"] {
        m.steer_turn(&id, &turn, input, input).await.unwrap();
    }
    let done = until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
    assert_eq!(done.thread.native_resume_id.as_deref(), Some("late"));
    assert_eq!(done.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(),
        ["first", "one", "second", "third", "two", "three"]);
    let ReplayResult::Events(events) = m.replay_since(&id, None, 0) else { panic!() };
    assert_eq!(events.iter().filter(|e| matches!(e.payload, HarnessEventPayload::TurnCompleted { .. })).count(), 1);
    m.shutdown().await;
}

#[tokio::test]
async fn agy_settings_relaunch_in_place_and_enforce_remote_approvals() {
    let f = Fixture::new();
    f.install("agy", AGY_LOOSE);
    let m = f.manager();
    let cap = &m.probe_capabilities().await[2];
    assert!(!cap.supports_live_settings);
    assert_eq!(cap.models[0].display_name, "Fixture V2");
    assert_eq!(
        cap.permission_modes,
        ["default", "plan", "accept-edits", "auto"]
    );
    let settings = |effort: &str, mode: &str| {
        ProviderSettings::Antigravity(AntigravitySettings {
            model: Some("fixture-v2".into()),
            effort: Some(effort.into()),
            mode: Some(mode.into()),
            api_credit_account_id: None,
        })
    };
    let remote = m.with_remote_scope(true, false);
    for mode in ["auto", "accept-edits"] {
        let err = remote
            .create_thread(
                Provider::Antigravity,
                f.cwd(),
                None,
                Some(settings("low", mode)),
                None,
                mode,
            )
            .await
            .unwrap_err();
        assert_eq!(err, "approval_scope_required");
    }
    let thread = m
        .create_thread(
            Provider::Antigravity,
            f.cwd(),
            None,
            Some(settings("medium", "default")),
            None,
            "new",
        )
        .await
        .unwrap();
    let id = &thread.thread_id;
    assert_eq!(
        thread.native_resume_id.as_deref(),
        Some("agy-authoritative")
    );
    let duplicate = m
        .create_thread(
            Provider::Antigravity,
            f.cwd(),
            thread.native_resume_id.clone(),
            None,
            None,
            "duplicate",
        )
        .await;
    assert_eq!(duplicate.unwrap_err(), "thread_already_open");
    for invalid in [settings("ultra", ""), settings("high", "bypass")] {
        assert_eq!(
            m.update_settings(id, invalid).await.unwrap_err(),
            "invalid_settings"
        );
    }
    remote
        .update_settings(id, settings("xhigh", "plan"))
        .await
        .unwrap();
    for mode in ["auto", "accept-edits"] {
        let err = remote
            .update_settings(id, settings("xhigh", mode))
            .await
            .unwrap_err();
        assert_eq!(err, "approval_scope_required");
    }
    for inherited in ["default", ""] {
        let updated = remote
            .update_settings(id, settings("xhigh", inherited))
            .await
            .unwrap();
        assert_eq!(updated.settings, settings("xhigh", "plan"));
    }
    let turn = remote.send_turn(id, "cancel", None, "send").await.unwrap();
    until(&m, id, |s| s.thread.active_turn_id.is_none()).await;
    assert_eq!(completion(&m, id, &turn.turn_id).0, "interrupted");
    let launches: Vec<Vec<String>> = fs::read_to_string(f.0.join("agy.argv"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(launches.len(), 2);
    assert!(!launches[0].iter().any(|arg| arg.starts_with("--mode=")));
    assert!(launches[0].iter().any(|arg| arg == "--effort=medium"));
    for arg in [
        "--model=fixture-v2",
        "--conversation=agy-authoritative",
        "--effort=xhigh",
        "--mode=plan",
    ] {
        assert!(launches[1].iter().any(|a| a == arg));
    }
    m.shutdown().await;
}

// P1-7: agy has no handshake and no interrupt request.
#[tokio::test]
async fn agy_startup_failure_fresh_relaunch_interrupt_and_crash_reason() {
    let f = Fixture::new();
    f.install("agy", AGY_LOOSE);
    let m = f.manager();
    assert!(m.probe_capabilities_fresh().await[2].supports_interrupt);
    let launches = || -> Vec<Vec<String>> {
        fs::read_to_string(f.0.join("agy.argv"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    let new = |cmd: &'static str| {
        m.create_thread(Provider::Antigravity, f.cwd(), None, None, None, cmd)
    };

    // A CLI that exits at once with a missing-login stderr maps cleanly to agy_login_required.
    fs::write(f.0.join("agy.fail"), []).unwrap();
    let err = new("fail").await.unwrap_err();
    assert_eq!(err, "agy_login_required", "{err}");
    assert!(m.list_threads().is_empty());
    fs::remove_file(f.0.join("agy.fail")).unwrap();

    // One that dies before it ever named a conversation left nothing to resume. The
    // thread is not dead for good: its first turn starts a fresh process.
    fs::write(f.0.join("agy.late"), []).unwrap();
    let id = new("late").await.unwrap().thread_id;
    timeout(Duration::from_secs(3), async {
        while m.stderr_bytes(&id).is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // A local reply on the fresh thread must leave last_started unset so relaunch works.
    let receipt = m.send_turn(&id, "/quota", None, "quota").await.unwrap();
    assert!(receipt.turn_id.starts_with("local:"));
    assert!(m.get_snapshot(&id).unwrap().thread.last_completed_seq.is_none());
    fs::remove_file(f.0.join("agy.late")).unwrap();
    let turn = m.send_turn(&id, "hello", None, "fresh").await.unwrap();
    until(&m, &id, |s| s.thread.status == ThreadRunStatus::Idle).await;
    assert_eq!(completion(&m, &id, &turn.turn_id).0, "completed");
    let fresh = launches().pop().unwrap();
    assert!(!fresh.iter().any(|arg| arg.starts_with("--conversation")));

    // Stop ends the process, and the turn ends as interrupted rather than failed.
    let turn = m.send_turn(&id, "hold", None, "hold").await.unwrap();
    m.interrupt_turn(&id, Some(&turn.turn_id), "stop")
        .await
        .unwrap();
    let snap = until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
    assert_eq!(snap.thread.status, ThreadRunStatus::Idle);
    assert_eq!(
        completion(&m, &id, &turn.turn_id),
        ("interrupted".into(), None)
    );
    // The next turn resumes the conversation in a new process.
    let turn = m.send_turn(&id, "hello", None, "resumed").await.unwrap();
    until(&m, &id, |s| s.thread.status == ThreadRunStatus::Idle).await;
    assert_eq!(completion(&m, &id, &turn.turn_id).0, "completed");
    let resumed = launches().pop().unwrap();
    assert!(resumed.contains(&"--conversation=agy-authoritative".to_string()));

    // Only the fixed transport code reaches the snapshot and replay stream.
    let crash = m.send_turn(&id, "crash", None, "crash").await.unwrap();
    let snap = until(&m, &id, |s| s.thread.status == ThreadRunStatus::Error).await;
    assert_eq!(snap.thread.last_error.as_deref(), Some("transport_closed"));
    assert_eq!(completion(&m, &id, &crash.turn_id), ("failed".into(), Some("transport_closed".into())));
    m.shutdown().await;
}

#[tokio::test]
async fn stray_stdout_lines_do_not_take_down_the_shared_transport() {
    let f = Fixture::new();
    f.install(
        "codex",
        &CODEX.replace(
            "    elif method in ('thread/start','thread/resume'):",
            "    elif method in ('thread/start','thread/resume'):\n        print('', flush=True)\n        print('WARN: not a protocol frame', flush=True)\n        print('{\"cut\":', flush=True)",
        ),
    );
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    m.send_turn(&id, "hold", None, "hold").await.unwrap();
    m.interrupt_turn(&id, None, "stop").await.unwrap();
    until(&m, &id, |s| s.thread.status == ThreadRunStatus::Idle).await;
    assert_eq!(
        log(&f, "codex")
            .iter()
            .filter(|r| r["method"] == "initialize")
            .count(),
        1
    );
    m.shutdown().await;
}

#[tokio::test]
async fn a_failed_first_prompt_leaves_no_orphan_thread() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    let m = f.manager();
    // The first prompt kills the app-server. The caller gets an error and no thread
    // ID, so a thread left behind could never be reached or closed.
    let failed = m
        .create_thread(
            Provider::Codex,
            f.cwd(),
            None,
            None,
            Some("crash".into()),
            "orphan",
        )
        .await;
    assert!(failed.is_err());
    assert!(m.list_threads().is_empty());
    assert!(m.get_snapshot("thread-x").is_none());
    // The same native thread can be opened again.
    assert_eq!(create(&m, &f, Provider::Codex).await, "thread-x");
    m.shutdown().await;
}

// P1-3: a slow command must not stall pings, subscriptions or other commands.
#[tokio::test]
async fn websocket_commands_do_not_hold_up_the_socket() {
    let f = Fixture::new();
    f.install(
        "codex",
        &CODEX.replace(
            "    elif method in ('thread/start','thread/resume'):",
            "    elif method in ('thread/start','thread/resume'):\n        import time\n        while not (root/'continue-create').exists(): time.sleep(.01)",
        ),
    );
    let m = f.manager();
    let (mut ws, server) = ws_connect(&m, || None).await;
    assert_eq!(ws_recv(&mut ws).await["op"], "hello");
    ws_send(
        &mut ws,
        json!({"op":"create_thread","command_id":"slow","provider":"codex","cwd":f.cwd()}),
    )
    .await;
    // The create is now waiting on the CLI. Everything else still gets through.
    ws_send(&mut ws, json!({"op":"ping","ts":7})).await;
    assert_eq!(ws_recv(&mut ws).await, json!({"op":"pong","ts":7}));
    ws_send(
        &mut ws,
        json!({"op":"subscribe","targets":[{"thread_id":"unknown","after_seq":0}]}),
    )
    .await;
    assert_eq!(ws_recv(&mut ws).await["code"], "thread_not_found");
    ws_send(
        &mut ws,
        json!({"op":"interrupt_turn","command_id":"other","thread_id":"unknown"}),
    )
    .await;
    let other = ws_recv(&mut ws).await;
    assert_eq!(
        (&other["command_id"], &other["error"]),
        (&json!("other"), &json!("thread_not_found"))
    );
    fs::write(f.0.join("continue-create"), []).unwrap();
    let ack = ws_recv(&mut ws).await;
    assert_eq!(
        ack,
        json!({"op":"command_ack","command_id":"slow","ok":true,"thread_id":"thread-x"})
    );
    server.abort();
    m.shutdown().await;
}

/// Asks before each of three shell commands. The last one is a pipeline.
const CLAUDE_BASH: &str = r#"
if sys.argv[1:]==['--version']:
    print('fixture 1.0')
    sys.exit(0)
def ask(n, command):
    rules = [dict(type='addRules',rules=[dict(toolName='Bash',ruleContent='git status')],behavior='allow',destination='session')] if n=='a1' else []
    emit(dict(type='control_request',request_id=n,request=dict(subtype='can_use_tool',tool_name='Bash',tool_use_id=n,input=dict(command=command),permission_suggestions=rules)))
def allowed(resp, command):
    assert resp['response']==dict(behavior='allow',updatedInput=dict(command=command)), resp
for r in frames():
    if r['type']=='control_request':
        if r['request']['subtype']=='initialize':
            emit(dict(type='system',subtype='init',session_id='session-grants',model='sonnet',slash_commands=[]))
        emit(dict(type='control_response',response=dict(subtype='success',request_id=r['request_id'],response={})))
    elif r['type']=='user':
        if r['message']['content'][0]['text']=='go': ask('a1','git status')
        else:
            assert denied
            emit(dict(type='result',subtype='success',is_error=False,result='done',usage=dict(input_tokens=1,output_tokens=1)))
    elif r['type']=='control_response':
        resp=r['response']
        if resp['request_id']=='a1':
            assert resp['response'].pop('updatedPermissions')[0]['rules']==[dict(toolName='Bash',ruleContent='git status')]
            allowed(resp,'git status')
            ask('a2','git private-fixture')
        elif resp['request_id']=='a2':
            allowed(resp,'git private-fixture')
            ask('a3','git log | head')
        else:
            assert resp['response']==dict(behavior='deny',message='User declined',interrupt=False), resp
            denied = True
"#;

#[tokio::test]
async fn claude_accepts_for_the_session_steers_mid_turn_and_notifies() {
    let f = Fixture::new();
    f.install("claude", CLAUDE_BASH);
    let m = f.manager();
    let caps = m.probe_capabilities().await;
    let claude = caps.iter().find(|c| c.provider == Provider::Claude).unwrap();
    assert!(claude.available && claude.supports_steer);
    let id = create(&m, &f, Provider::Claude).await;
    let turn = m.send_turn(&id, "go", None, "go").await.unwrap().turn_id;
    let command = |a: &ApprovalRequest| a.tool_input.as_ref().unwrap()["command"].clone();
    let options = |a: &ApprovalRequest| a.options.iter().map(|o| o.id.clone()).collect::<Vec<_>>();

    let first = next_approval(&m, &id).await;
    assert_eq!(command(&first), "git status");
    assert_eq!(options(&first), ["accept", "accept_session", "decline", "cancel"]);
    // Whoever looked away is told, without the arguments of the command.
    let notice = ("🔐 Claude Code 승인 필요".to_string(), "git status".to_string());
    assert_eq!(notifier::sent(&id), std::slice::from_ref(&notice));

    // Claude asks again when the next git command falls outside its suggested rule.
    m.resolve_approval(&first.approval_id, decision(&first, "accept_session"))
        .unwrap();
    let second = next_approval(&m, &id).await;
    assert_eq!(command(&second), "git private-fixture");
    assert_eq!(options(&second), ["accept", "decline", "cancel"]);
    assert_eq!(notifier::sent(&id).last().unwrap().1, "git");
    m.resolve_approval(&second.approval_id, decision(&second, "accept")).unwrap();
    let piped = until(&m, &id, |s| {
        s.pending_approvals.first().is_some_and(|a| a.approval_id != first.approval_id)
    })
    .await
    .pending_approvals
    .remove(0);
    assert_eq!(command(&piped), "git log | head");
    assert_eq!(options(&piped), ["accept", "decline", "cancel"]);
    assert_eq!(notifier::sent(&id), [notice, ("🔐 Claude Code 승인 필요".into(), "git".into()), ("🔐 Claude Code 승인 필요".into(), "git log".into())]);

    // A message sent while the turn runs reaches the CLI and joins that turn.
    assert_eq!(
        m.steer_turn(&id, "stale", "x", "stale").await.unwrap_err(),
        "turn_mismatch"
    );
    m.steer_turn(&id, &turn, "그리고 이것도", "steer").await.unwrap();
    let said = |v: &Value| v["message"]["content"][0]["text"].clone();
    let users = || {
        let frames = log(&f, "claude");
        let users = frames.iter().filter(|v| v["type"] == "user");
        users.map(said).collect::<Vec<_>>()
    };
    // The write was acknowledged. The fixture logs the frame once it has read it.
    for _ in 0..300 {
        if users().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    assert_eq!(users(), ["go", "그리고 이것도"]);
    let snapshot = m.get_snapshot(&id).unwrap();
    assert!(snapshot.items.iter().any(|i| {
        i.role == ChatRole::User && i.text == "그리고 이것도" && i.turn_id.as_deref() == Some(&*turn)
    }));
    let idle = until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
    assert!(idle.pending_approvals.is_empty());
    assert_eq!(m.resolve_approval(&piped.approval_id, decision(&piped, "accept")).unwrap_err(), "approval_not_pending");
    let ReplayResult::Events(events) = m.replay_since(&id, None, 0) else { panic!() };
    assert!(events.iter().any(|e| matches!(&e.payload, HarnessEventPayload::ApprovalResolved { approval_id, decision }
        if approval_id == &piped.approval_id && decision == "cancel")));
    assert_eq!(completion(&m, &id, &turn).0, "completed");
    m.shutdown().await;
}

#[tokio::test]
async fn claude_prompts_for_each_file_edit_after_a_session_grant() {
    let f = Fixture::new();
    let script = r#"
def edit(path):
    rules = [dict(type='addRules', rules=[dict(toolName='Edit',ruleContent=path)], destination='session')]
    emit(dict(type='control_request', request_id=path, request=dict(subtype='can_use_tool',
        tool_name='Edit', input=dict(file_path=path), permission_suggestions=rules)))
for r in frames():
    if r['type']=='control_request':
        emit(dict(type='control_response',response=dict(subtype='success',request_id=r['request_id'],response={})))
    elif r['type']=='user': edit('first.txt')
    elif r['response']['request_id']=='first.txt':
        assert r['response']['response']['updatedPermissions'][0]['rules'][0]['ruleContent']=='first.txt'
        edit('second.txt')
"#;
    f.install("claude", script);
    let m = f.manager();
    let id = create(&m, &f, Provider::Claude).await;
    m.send_turn(&id, "edit", None, "edit").await.unwrap();
    let first = next_approval(&m, &id).await;
    m.resolve_approval(&first.approval_id, decision(&first, "accept_session")).unwrap();
    let second = next_approval(&m, &id).await;
    assert_eq!(second.tool_input.as_ref().unwrap()["file_path"], "second.txt");
    m.resolve_approval(&second.approval_id, decision(&second, "decline")).unwrap();
    m.shutdown().await;
}

#[tokio::test]
async fn codex_recovers_from_a_refused_turn_and_a_hung_interrupt() {
    let f = Fixture::new();
    f.install(
        "codex",
        &CODEX
            .replace(
                "        prompt=params['input'][0]['text']\n",
                "        prompt=params['input'][0]['text']\n        if params.get('model')=='refused':\n            emit(dict(id=r['id'],error=dict(code=-32000,message='model refused')))\n            continue\n",
            )
            .replace("            assert params['threadId']==t", "            t=params['threadId']")
            .replace("        prompt=params['input'][0]['text']", "        t=params['threadId']\n        prompt=params['input'][0]['text']")
            .replace(
                "        assert params==dict(threadId=t,turnId=turn)\n",
                "        assert params==dict(threadId=t,turnId=turn)\n        if (root/'hang').exists(): continue\n",
            ),
    );
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    let before = m.get_snapshot(&id).unwrap().thread;

    // Settings that Codex turns down do not stay on the thread.
    let refused = ProviderSettings::Codex(CodexSettings {
        model: Some("refused".into()),
        ..Default::default()
    });
    m.send_turn(&id, "hello", Some(refused), "refused").await.unwrap_err();
    let after = m.get_snapshot(&id).unwrap().thread;
    assert_eq!((after.settings, after.model), (before.settings, before.model));
    assert_eq!(after.active_turn_id, None);

    let other = m.create_thread(Provider::Codex, f.cwd(), Some("second".into()), None, None, "other").await.unwrap();
    let other_turn = m.send_turn(&other.thread_id, "hold", None, "other-turn").await.unwrap();
    // An unanswered interrupt keeps the active turn reachable on the same pipe.
    let turn = m.send_turn(&id, "hold", None, "hold").await.unwrap().turn_id;
    let pid = fs::read_to_string(f.0.join("owned.pid")).unwrap();
    fs::write(f.0.join("hang"), []).unwrap();
    m.set_rpc_timeout(Duration::from_millis(300));
    assert_eq!(m.interrupt_turn(&id, None, "stop").await.unwrap_err(), "rpc_timeout");
    assert_eq!(m.close_thread(&id).await.unwrap_err(), "rpc_timeout");
    assert_eq!(m.get_snapshot(&id).unwrap().thread.active_turn_id.as_ref(), Some(&turn));

    assert_eq!(m.get_snapshot(&other.thread_id).unwrap().thread.active_turn_id, Some(other_turn.turn_id));
    fs::remove_file(f.0.join("hang")).unwrap();
    m.set_rpc_timeout(Duration::from_secs(20));
    m.interrupt_turn(&id, Some(&turn), "retry").await.unwrap();
    until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
    assert_eq!(completion(&m, &id, &turn), ("interrupted".into(), None));
    m.send_turn(&id, "hold", None, "again").await.unwrap();
    assert_eq!(fs::read_to_string(f.0.join("owned.pid")).unwrap(), pid);
    m.shutdown().await;
}

#[tokio::test]
async fn continue_from_carries_a_bounded_preamble_into_a_fresh_chat() {
    let f = Fixture::new();
    f.install("claude", &claude_fixture());
    f.install("agy", AGY_LOOSE);
    let m = f.manager();
    let past = format!("past-{}", Uuid::new_v4());
    let long = "가".repeat(5000);
    let mut said: Vec<(&str, String)> = (0..30)
        .map(|n| (if n % 2 == 0 { "user" } else { "assistant" }, format!("turn-{n}. {long}")))
        .collect();
    said.push(("assistant", "마지막 답변".into()));
    let borrowed: Vec<_> = said.iter().map(|(role, text)| (*role, text.as_str())).collect();
    sessions::archive(Provider::Codex, &past, "지난 대화", &borrowed);
    let from = |id: &str| {
        Some(ContinueFrom {
            provider: Provider::Codex,
            session_id: id.into(),
        })
    };
    const INTRO: &str = "This chat continues an earlier OpenAI Codex conversation.";
    const CARRY_ON: &str = "이전 대화에 이어서 계속 진행해 주세요.";

    // Omitting wait_for_prompt keeps the automatic first turn and drops resume_id.
    let req = serde_json::from_value(json!({
        "provider": "claude", "cwd": f.cwd(), "resume_id": "resume",
        "continue_from": from(&past), "command_id": "continue"
    })).unwrap();
    let t = m.create_thread_from(req).await.unwrap();
    assert_eq!(t.title, "지난 대화");
    assert!(t.remote_shared);
    assert_eq!(t.native_resume_id.as_deref(), Some("session-authoritative"));
    let argv = fs::read_to_string(f.0.join("claude.argv")).unwrap();
    assert!(!argv.contains("--resume"), "{argv}");
    // The fixture asks for an approval once it has read the prompt.
    next_approval(&m, &t.thread_id).await;
    let frames = log(&f, "claude");
    let sent = frames.iter().find(|v| v["type"] == "user").unwrap();
    let text = sent["message"]["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with(INTRO) && text.ends_with(CARRY_ON), "{text}");
    assert!(text.contains("Title: 지난 대화\nFolder: /past/project\n"));
    // The first request and the newest turns are kept, each clipped, and the whole stays near 6 KB.
    assert!(text.contains("[Assistant]\n마지막 답변") && text.contains("[Assistant]\nturn-29. "));
    assert!(text.contains("[User]\nturn-0. ") && !text.contains("turn-1. ") && !text.contains(&long));
    assert!(text.len() < 7 * 1024, "{}", text.len());
    // The transcript shows the earlier conversation and what was asked, not the preamble.
    let items = m.get_snapshot(&t.thread_id).unwrap().items;
    assert!(items.iter().any(|i| i.id == "hist:0" && i.role == ChatRole::User && i.turn_id.is_none()));
    assert!(items.iter().any(|i| i.id == "hist:30" && i.role == ChatRole::Assistant && i.text == "마지막 답변"));
    assert!(items.iter().any(|i| i.role == ChatRole::User && i.turn_id.is_some() && i.text == CARRY_ON));
    assert!(!items.iter().any(|i| i.text.contains(INTRO)));

    // Antigravity gets no `--conversation=`, and only the first turn carries the context.
    let t = m
        .create_thread_ext(Provider::Antigravity, f.cwd(), Some("resume".into()), from(&past), None, Some("이어서".into()), "continue-agy")
        .await
        .unwrap();
    assert_eq!(t.title, "지난 대화");
    until(&m, &t.thread_id, |s| s.thread.active_turn_id.is_none()).await;
    m.send_turn(&t.thread_id, "again", None, "again").await.unwrap();
    until(&m, &t.thread_id, |s| s.thread.active_turn_id.is_none()).await;
    let argv = fs::read_to_string(f.0.join("agy.argv")).unwrap();
    assert!(!argv.contains("--conversation"), "{argv}");
    let frames = log(&f, "agy");
    let sent: Vec<_> = frames.iter().map(|v| v["message"]["content"].as_str().unwrap()).collect();
    assert!(sent[0].starts_with(INTRO) && sent[0].ends_with("\n\n이어서"), "{}", sent[0]);
    assert_eq!(sent[1], "again");

    // A session nobody can read leaves no thread behind, and its ID is never a flag.
    let open = m.list_threads().len();
    for (id, code) in [("past-unknown", "session_unavailable"), ("--flag", "invalid_resume_id")] {
        let err = m
            .create_thread_ext(Provider::Claude, f.cwd(), None, from(id), None, None, id)
            .await
            .unwrap_err();
        assert_eq!(err, code);
    }
    assert_eq!(m.list_threads().len(), open);
    m.shutdown().await;
}

fn legacy_threads(path: &std::path::Path) -> PathBuf {
    // A final debounced write from the old manager must not replace the simulated older file.
    let mut saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    saved.as_object_mut().unwrap().remove("pending_continuations");
    let legacy = path.with_file_name("legacy.json");
    fs::write(&legacy, saved.to_string()).unwrap();
    legacy
}

#[tokio::test]
async fn empty_codex_chat_starts_fresh_only_until_its_first_turn() {
    for reconnect in ["restart", "reset", "legacy"] {
        let f = Fixture::new();
        fs::create_dir(f.0.join("rollouts")).unwrap();
        let mut path = f.0.join("threads.json");
        let m = switching(&f).with_persistence(&path);
        let id = create(&m, &f, Provider::Codex).await;
        m.set_remote_shared(&id, false).unwrap();
        let m = if reconnect != "reset" {
            m.shutdown().await;
            if reconnect == "legacy" { path = legacy_threads(&path); }
            f.manager().with_persistence(&path)
        } else {
            m.reset_codex_runtime().await;
            m
        };
        let first = say(&m, &id, "first ask").await;
        let native = first.thread.native_resume_id.unwrap();
        assert_ne!(native, id);
        assert_eq!(log(&f, "codex").iter().any(|r| r["method"] == "thread/resume"), reconnect == "legacy");
        m.shutdown().await;
        let m = f.manager().with_persistence(&path);
        let second = say(&m, &id, "second ask").await;
        assert_eq!(second.thread.native_resume_id.as_ref(), Some(&native));
        assert!(log(&f, "codex").iter().any(|r| r["method"] == "thread/resume" && r["params"]["threadId"] == native));
        assert_eq!(told(&f, Provider::Codex), ["first ask", "second ask"]);
        m.shutdown().await;
    }
}

#[tokio::test]
async fn interrupted_codex_turn_without_items_still_resumes_after_restart() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    let path = f.0.join("threads.json");
    let m = f.manager().with_persistence(&path);
    let id = create(&m, &f, Provider::Codex).await;
    m.send_turn(&id, "hold", None, "first").await.unwrap();
    m.interrupt_turn(&id, None, "stop").await.unwrap();
    let idle = until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
    assert!(idle.items.is_empty() && idle.thread.last_completed_seq.is_none());
    m.shutdown().await;
    let m = f.manager().with_persistence(&path);
    switch(&m, &id, Provider::Claude).await;
    let back = switch(&m, &id, Provider::Codex).await;
    assert_eq!(back.native_resume_id.as_ref(), Some(&id));
    m.send_turn(&id, "hold", None, "next").await.unwrap();
    assert!(log(&f, "codex").iter().any(|r| r["method"] == "thread/resume" && r["params"]["threadId"] == id));
    m.shutdown().await;
}

async fn enter_codex_api_mode(m: &HarnessManager, id: &str) {
    enter_api_mode(m, id, ProviderSettings::Codex(CodexSettings { api_credit_account_id: Some("auto".into()), ..Default::default() })).await;
}
fn api_answer(model: &str) -> harness::NativeApiModelResponse {
    harness::NativeApiModelResponse {
        account_id: "fixture".into(), account_label: "fixture".into(), model: model.into(), failovers: 0,
        raw_output: json!([]), tool_calls: vec![], assistant_text: "api answer".into(),
        input_tokens: 1, output_tokens: 1, cached_input_tokens: 0, reasoning_tokens: 0,
    }
}
async fn enter_api_mode(m: &HarnessManager, id: &str, paid: ProviderSettings) {
    m.set_native_api_runner(Arc::new(|_, _| Box::pin(async { Ok(api_answer("api")) })));
    m.update_settings(id, paid).await.unwrap();
}

#[tokio::test]
async fn unpinning_an_idle_cli_does_not_offer_the_old_model_as_default() {
    for provider in [Provider::Claude, Provider::Antigravity] {
        let f = Fixture::new();
        let m = switching(&f);
        let id = create(&m, &f, provider).await;
        assert!(m.reap_idle_thread(&id).await);
        let pin = serde_json::from_value(json!({"provider":provider,"model":"pinned"})).unwrap();
        assert_eq!(m.update_settings(&id, pin).await.unwrap().model.as_deref(), Some("pinned"));
        let cleared = m.update_settings(&id, ProviderSettings::default_for(provider)).await.unwrap();
        assert_eq!(cleared.model, None);
        let actual = if provider == Provider::Claude { "sonnet" } else { "fixture" };
        assert_eq!(say(&m, &id, "next").await.thread.model.as_deref(), Some(actual));
        m.shutdown().await;
    }
}

#[tokio::test]
async fn returning_to_codex_with_an_explicit_unpin_resolves_the_default() {
    let f = Fixture::new();
    let m = switching(&f);
    let pin = ProviderSettings::Codex(CodexSettings { model: Some("pinned".into()), ..Default::default() });
    let id = create(&m, &f, Provider::Codex).await;
    m.update_settings(&id, pin).await.unwrap();
    say(&m, &id, "first").await;
    switch(&m, &id, Provider::Claude).await;
    let auto = ProviderSettings::Codex(CodexSettings { effort: Some("low".into()), ..Default::default() });
    let back = m.switch_cli(&id, Provider::Codex, Some(auto), "back").await.unwrap();
    assert_eq!(back.model, None);
    say(&m, &id, "next").await;
    let frames = log(&f, "codex");
    let turn = frames.iter().rfind(|r| r["method"] == "turn/start").unwrap();
    assert_eq!(turn["params"]["model"], "default-model");
    m.shutdown().await;
}

#[tokio::test]
async fn unpinning_a_credit_model_clears_it_until_the_next_answer() {
    for (provider, pin, default) in [
        (Provider::Antigravity, "gemini-2.5-flash", "gemini-2.5-pro"),
        (Provider::Codex, "gpt-5-mini", "gpt-5.4"),
        (Provider::Claude, "haiku", "sonnet"),
    ] {
        let f = Fixture::new();
        let m = switching(&f);
        let settings = |model: Option<&str>| serde_json::from_value(json!({
            "provider":provider, "api_credit_account_id":"auto", "model":model, "effort":"xhigh"
        })).unwrap();
        let id = create(&m, &f, provider).await;
        let pinned = m.update_settings(&id, settings(Some(pin))).await.unwrap();
        assert_eq!(pinned.model.as_deref(), Some(pin));
        let cleared = m.update_settings(&id, settings(None)).await.unwrap();
        assert_eq!(cleared.model, None, "{provider:?}");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        if provider == Provider::Claude {
            f.install("claude", &CLAUDE_NATIVE.replace("if text=='/usage':", "if text=='next': result()\n        elif text=='/usage':"));
            m.set_claude_api_hooks(Arc::new(|_, account_id| Box::pin(async move {
                Ok(harness::ClaudeApiLaunchEnv { account_id, api_key_or_token: "fixture".into(), base_url: None, tracked_by_proxy: false })
            })), Arc::new(|_, _, _, _, _| {}), Arc::new(|_| {}));
        } else {
            m.set_native_api_runner(Arc::new(move |req, _| {
                tx.send((req.model, req.effort)).unwrap();
                Box::pin(async move { Ok(api_answer(default)) })
            }));
        }
        let answered = say(&m, &id, "next").await.thread;
        if provider != Provider::Claude {
            assert_eq!(rx.try_recv().unwrap(), (None, Some("xhigh".into())));
        }
        assert_eq!(answered.model.as_deref(), Some(default));
        assert_eq!(m.update_settings(&id, settings(None)).await.unwrap().model, answered.model);
        if provider == Provider::Claude {
            m.update_settings(&id, settings(Some(pin))).await.unwrap();
            let resolved = m.update_settings(&id, settings(None)).await.unwrap();
            assert_eq!(resolved.model.as_deref(), Some("claude-fable-5-2"));
        }
        m.shutdown().await;
    }
}

/// A chat that is with Codex now, although its only turn so far ran on API credits or in another CLI.
async fn unstarted_codex_chat(m: &HarnessManager, f: &Fixture, paid: bool) -> String {
    if !paid {
        let id = create(m, f, Provider::Claude).await;
        say(m, &id, "first ask").await;
        switch(m, &id, Provider::Codex).await;
        return id;
    }
    let credits = ProviderSettings::Codex(CodexSettings { api_credit_account_id: Some("auto".into()), ..Default::default() });
    let id = m.create_thread(Provider::Codex, f.cwd(), None, Some(credits), None, "create").await.unwrap().thread_id;
    m.set_native_api_runner(Arc::new(|_, _| Box::pin(async { Ok(api_answer("api")) })));
    say(m, &id, "first ask").await;
    m.update_settings(&id, ProviderSettings::default_for(Provider::Codex)).await.unwrap();
    id
}

#[tokio::test]
async fn codex_lists_skills_without_a_native_thread_and_mcp_servers_with_one() {
    for (paid, older) in [(true, false), (false, false), (false, true)] {
        let f = Fixture::new();
        fs::create_dir(f.0.join("rollouts")).unwrap();
        let path = f.0.join("threads.json");
        let m = switching(&f).with_persistence(&path);
        let id = unstarted_codex_chat(&m, &f, paid).await;
        assert_eq!(say(&m, &id, "/skills").await.thread.native_resume_id, None);
        let frames = log(&f, "codex");
        // The temporary folder of macOS is reached through a link, which a chat on API credits resolves.
        let folder = [json!({"cwds":[f.cwd()]}), json!({"cwds":[f.0.canonicalize().unwrap()]})];
        assert!(frames.iter().any(|r| r["method"] == "skills/list" && folder.contains(&r["params"])));
        assert!(!frames.iter().any(|r| r["method"] == "thread/start"));
        // Codex only knows the MCP servers of a project through a thread in it.
        let asked = || log(&f, "codex").iter().filter(|r| r["method"] == "mcpServerStatus/list")
            .map(|r| r["params"]["threadId"].as_str().unwrap_or_default().to_owned()).collect::<Vec<_>>();
        let empty = say(&m, &id, "/mcp").await.thread.native_resume_id.unwrap();
        assert_eq!(asked(), [empty.as_str()]);
        m.shutdown().await;
        if older { // Files from before `unstarted_sessions`.
            let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            saved.as_object_mut().unwrap().remove("unstarted_sessions").unwrap();
            fs::write(&path, saved.to_string()).unwrap();
        }
        // Nothing was said in that thread, so Codex cannot resume it.
        let m = f.manager().with_persistence(&path);
        let native = say(&m, &id, "next").await.thread.native_resume_id.unwrap();
        assert_ne!(native, empty);
        let sent = told(&f, Provider::Codex);
        assert_eq!((sent.len(), sent[0].matches("[User]\nfirst ask\n\n[Assistant]\n").count()), (1, 1));
        let resumed = || log(&f, "codex").iter().filter(|r| r["method"] == "thread/resume").count();
        m.reset_codex_runtime().await;
        m.run_thread_command(&id, "skills", None).await.unwrap();
        assert_eq!(resumed(), 0);
        m.run_thread_command(&id, "mcp", None).await.unwrap();
        assert_eq!(resumed(), 1);
        assert_eq!(asked(), [empty, native.clone()]);
        assert_eq!(m.get_snapshot(&id).unwrap().thread.native_resume_id, Some(native));
        m.shutdown().await;
    }
}

#[tokio::test]
async fn codex_side_chats_and_forks_copy_a_chat_codex_has_not_started() {
    for paid in [true, false] {
        let f = Fixture::new();
        fs::create_dir(f.0.join("rollouts")).unwrap();
        let path = f.0.join("threads.json");
        let m = switching(&f).with_persistence(&path);
        let id = unstarted_codex_chat(&m, &f, paid).await;
        for (command, kind) in [("side", "side_forked"), ("fork", "forked"), ("mcp", "info"), ("side", "side_forked")] {
            let response = m.run_thread_command(&id, command, None).await.unwrap();
            assert_eq!(response.kind, kind);
            let Some(child) = response.thread else { continue };
            assert_eq!(child.status, ThreadRunStatus::Idle);
            assert!(m.get_snapshot(&child.thread_id).unwrap().items.iter().any(|i| i.text == "first ask"));
            say(&m, &child.thread_id, command).await;
        }
        m.shutdown().await;
        let m = f.manager().with_persistence(&path);
        for prompt in ["next", "again"] { say(&m, &id, prompt).await; }
        let sent = told(&f, Provider::Codex);
        assert_eq!(sent.len(), 5);
        for (text, prompt) in sent.iter().zip(["side", "fork", "side", "next"]) {
            assert_eq!(text.matches("[User]\nfirst ask\n\n[Assistant]\n").count(), 1);
            assert!(text.ends_with(&format!("--- end of earlier conversation ---\n\n{prompt}")));
        }
        assert_eq!(sent[4], "again");
        assert!(!log(&f, "codex").iter().any(|r| r["method"] == "thread/fork" || r["method"] == "thread/resume"));
        m.shutdown().await;
    }
}

#[tokio::test]
async fn codex_side_chats_and_forks_do_not_copy_what_nocap_answered_itself() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("rollouts")).unwrap();
    let m = switching(&f);
    let id = create(&m, &f, Provider::Codex).await;
    assert_eq!(say(&m, &id, "/status").await.items.len(), 2);
    for command in ["side", "fork"] {
        assert_eq!(m.run_thread_command(&id, command, None).await.unwrap_err(), "side_requires_turn");
    }
    assert_eq!(m.list_threads().len(), 1);
    switch(&m, &id, Provider::Claude).await;
    say(&m, &id, "first ask").await;
    assert_eq!(told(&f, Provider::Claude), ["first ask"]);
    switch(&m, &id, Provider::Codex).await;
    let child = m.run_thread_command(&id, "fork", None).await.unwrap().thread.unwrap();
    say(&m, &child.thread_id, "next").await;
    let sent = told(&f, Provider::Codex);
    assert!(sent[0].contains("[User]\nfirst ask"));
    assert!(!sent[0].contains("/status") && !sent[0].contains("## OpenAI Codex Status"));
    assert!(m.get_snapshot(&id).unwrap().items.iter().any(|i| i.text == "/status"));
    m.shutdown().await;
}

#[tokio::test]
async fn codex_missing_rollout_replays_the_whole_pending_chat_only_once() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("rollouts")).unwrap();
    let path = f.0.join("threads.json");
    let m = switching(&f).with_persistence(&path);
    let id = waiting_fork(&m, &f, Provider::Codex).await;
    enter_codex_api_mode(&m, &id).await;
    say(&m, &id, "paid ask").await;
    m.update_settings(&id, ProviderSettings::default_for(Provider::Codex)).await.unwrap();
    m.shutdown().await;
    // Old clients could save a native ID before turn/start, alongside only the last handover.
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    saved["threads"][0]["thread"]["native_resume_id"] = json!("missing");
    saved["pending_continuations"][&id] = json!("api answer");
    fs::write(&path, saved.to_string()).unwrap();
    let m = f.manager().with_persistence(&path);
    let native = say(&m, &id, "next").await.thread.native_resume_id.unwrap();
    assert_ne!(native, "missing");
    let sent = told(&f, Provider::Codex);
    assert!(sent[0].contains("[User]\nfirst ask\n\n[Assistant]\nearlier reply\n\n[User]\npaid ask\n\n[Assistant]\napi answer"));
    assert!(sent[0].ends_with("\n\nnext"));
    assert!(log(&f, "codex").iter().any(|r| r["method"] == "thread/resume" && r["params"]["threadId"] == "missing"));
    m.shutdown().await;
    fs::remove_file(f.0.join("rollouts").join(&native)).unwrap();
    let m = f.manager().with_persistence(&path);
    // A completed turn can also lose its rollout. Rebuild on a new native ID
    // while retaining the branch name and delivering only the new request.
    let recovered = say(&m, &id, "again").await.thread;
    let replacement = recovered.native_resume_id.unwrap();
    assert_ne!(replacement, native);
    assert_eq!(recovered.title, "[브랜치] fixture");
    let all = told(&f, Provider::Codex);
    assert_eq!(all.len(), sent.len() + 1);
    assert_eq!(&all[..sent.len()], sent.as_slice());
    let prompt = all.last().unwrap();
    assert_eq!(prompt.matches("[User]\nnext").count(), 1);
    assert!(prompt.ends_with("\n\nagain"));
    let names: Vec<_> = log(&f, "codex").into_iter().filter(|r| r["method"] == "thread/name/set").map(|r| r["params"].clone()).collect();
    assert_eq!(names, [
        json!({"threadId":native,"name":recovered.title}),
        json!({"threadId":replacement,"name":recovered.title}),
    ]);
    m.shutdown().await;
}

#[tokio::test]
async fn returning_to_subscription_preserves_the_pending_api_exchange_across_restart() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("rollouts")).unwrap();
    let path = f.0.join("threads.json");
    let m = switching(&f).with_persistence(&path);
    let id = create(&m, &f, Provider::Codex).await;
    say(&m, &id, "subscription ask").await;
    enter_codex_api_mode(&m, &id).await;
    assert_eq!(m.get_snapshot(&id).unwrap().thread.native_resume_id.as_ref(), Some(&id));
    let api = say(&m, &id, "api ask").await;
    assert!(api.items.iter().any(|i| i.text == "api answer"));
    m.update_settings(&id, ProviderSettings::default_for(Provider::Codex)).await.unwrap();
    m.shutdown().await;

    let m = f.manager().with_persistence(&path);
    let snap = say(&m, &id, "back").await;
    assert_eq!(snap.thread.native_resume_id.as_ref(), Some(&id));
    assert!(snap.items.iter().any(|i| i.role == ChatRole::User && i.text == "back"));
    m.shutdown().await;
    let m = f.manager().with_persistence(&path);
    say(&m, &id, "again").await;
    let sent = told(&f, Provider::Codex);
    assert_eq!(sent.len(), 3);
    assert!(sent[1].contains("[User]\napi ask\n\n[Assistant]\napi answer"));
    assert!(sent[1].ends_with("\n\nback"));
    assert_eq!(sent[2], "again");
    m.shutdown().await;
}

#[tokio::test]
async fn antigravity_also_hears_about_the_api_exchange_after_a_restart() {
    let f = Fixture::new();
    let path = f.0.join("threads.json");
    let m = switching(&f).with_persistence(&path);
    let id = create(&m, &f, Provider::Antigravity).await;
    let native = say(&m, &id, "subscription ask").await.thread.native_resume_id;
    assert!(native.is_some());
    let paid = ProviderSettings::Antigravity(AntigravitySettings { api_credit_account_id: Some("auto".into()), ..Default::default() });
    enter_api_mode(&m, &id, paid).await;
    say(&m, &id, "api ask").await;
    m.update_settings(&id, ProviderSettings::default_for(Provider::Antigravity)).await.unwrap();
    m.shutdown().await;
    let m = f.manager().with_persistence(&path);
    assert_eq!(say(&m, &id, "back").await.thread.native_resume_id, native);
    assert!(launches(&f, "agy").last().unwrap().contains(&format!("--conversation={}", native.unwrap())));
    say(&m, &id, "again").await;
    let sent = told(&f, Provider::Antigravity);
    assert_eq!(sent.len(), 3);
    assert!(sent[1].contains("[User]\napi ask\n\n[Assistant]\napi answer") && sent[1].ends_with("\n\nback"), "{}", sent[1]);
    assert_eq!(sent[2], "again");
    m.shutdown().await;
}

#[tokio::test]
async fn interrupted_first_turn_survives_billing_changes_and_restart() {
    for provider in [Provider::Claude, Provider::Codex] {
        let f = Fixture::new();
        let path = f.0.join("threads.json");
        f.install("claude", &claude_fixture());
        f.install("codex", CODEX);
        let m = f.manager().with_persistence(&path);
        let id = create(&m, &f, provider).await;
        // Codex can be stopped before it echoes any item. Only the local command is in the transcript.
        if provider == Provider::Codex { say(&m, &id, "/status").await; }
        m.send_turn(&id, "hold", None, "first").await.unwrap();
        m.interrupt_turn(&id, None, "stop").await.unwrap();
        let first = until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
        assert!(first.thread.last_completed_seq.is_none());
        let native = first.thread.native_resume_id.unwrap();
        let paid = serde_json::from_value(json!({"provider":provider, "api_credit_account_id":"auto"})).unwrap();
        m.update_settings(&id, paid).await.unwrap();
        m.update_settings(&id, ProviderSettings::default_for(provider)).await.unwrap();
        m.shutdown().await;
        let m = f.manager().with_persistence(&path);
        m.send_turn(&id, "hold", None, "next").await.unwrap();
        if provider == Provider::Claude {
            assert!(fs::read_to_string(f.0.join("claude.argv")).unwrap().contains(&format!("--resume={native}")));
        } else {
            assert!(log(&f, "codex").iter().any(|r| r["method"] == "thread/resume" && r["params"]["threadId"] == native));
        }
        m.shutdown().await;
    }
}

#[tokio::test]
async fn codex_api_round_trip_before_the_first_native_turn_starts_fresh_once() {
    for (exchange, restart_in_api) in [(true, false), (false, false), (true, true), (false, true)] {
        let f = Fixture::new();
        fs::create_dir(f.0.join("rollouts")).unwrap();
        let path = f.0.join("threads.json");
        let mut m = switching(&f).with_persistence(&path);
        let id = create(&m, &f, Provider::Codex).await;
        enter_codex_api_mode(&m, &id).await;
        assert_eq!(m.get_snapshot(&id).unwrap().thread.native_resume_id, None);
        if exchange { say(&m, &id, "api ask").await; }
        if restart_in_api {
            m.shutdown().await;
            m = f.manager().with_persistence(&path);
            assert_eq!(m.get_snapshot(&id).unwrap().thread.native_resume_id, None);
        }
        m.update_settings(&id, ProviderSettings::default_for(Provider::Codex)).await.unwrap();
        if !restart_in_api {
            m.shutdown().await;
            m = f.manager().with_persistence(&path);
        }
        let first = say(&m, &id, "back").await;
        let native = first.thread.native_resume_id.unwrap();
        assert_ne!(native, id);
        assert_eq!(first.thread.model.as_deref(), Some("m"));
        let frames = log(&f, "codex");
        assert!(!frames.iter().any(|r| r["method"] == "thread/resume"));
        assert_eq!(frames.iter().filter(|r| r["method"] == "thread/start").count(), 2);
        let sent = told(&f, Provider::Codex);
        assert_eq!(sent.len(), 1);
        if exchange {
            assert_eq!(sent[0].matches("[User]\napi ask\n\n[Assistant]\napi answer").count(), 1);
            assert!(sent[0].ends_with("\n\nback"));
        } else {
            assert_eq!(sent[0], "back");
        }
        m.shutdown().await;
        let m = f.manager().with_persistence(&path);
        say(&m, &id, "again").await;
        let frames = log(&f, "codex");
        let resumes: Vec<_> = frames.iter().filter(|r| r["method"] == "thread/resume").collect();
        assert_eq!(resumes.len(), 1);
        assert_eq!(resumes[0]["params"]["threadId"], native);
        assert_eq!(told(&f, Provider::Codex)[1..], ["again"]);
        m.shutdown().await;
    }
}

#[tokio::test]
async fn phone_forks_wait_for_a_message_but_side_questions_start_immediately() {
    async fn command(ws: &mut Client, frame: Value) -> Value {
        let command_id = frame["command_id"].clone();
        ws_send(ws, frame).await;
        loop {
            let reply = ws_recv(ws).await;
            if reply["op"] == "hello" || reply["op"] == "mobile_alert" { continue; }
            assert_eq!(reply["op"], "command_ack", "{reply}");
            assert_eq!(reply["command_id"], command_id);
            assert_eq!(reply["ok"], json!(true), "{reply}");
            return reply;
        }
    }
    for initial in [None, Some(" "), Some("side question")] {
        let f = Fixture::new();
        f.install("claude", &claude_fixture());
        let m = f.manager();
        let past = Uuid::new_v4().to_string();
        sessions::archive(Provider::Claude, &past, "fixture", &[("user", "first ask"), ("assistant", "earlier reply")]);
        let (revoke, _) = tokio::sync::broadcast::channel(4);
        let (mut ws, server) = ws_connect(&m, move || Some(harness::ws::WsDevice {
            id: "device".into(), revocations: revoke.subscribe(),
            scope: Box::new(|| Some(harness::RemoteScope { write: true, approvals: true })),
        })).await;
        assert_eq!(ws_recv(&mut ws).await["op"], "hello");
        let mut frame = json!({"op":"create_thread","command_id":"fork","provider":"claude","cwd":f.cwd(),
            "continue_from":{"provider":"claude","session_id":past}});
        if let Some(prompt) = initial { frame["initial_prompt"] = json!(prompt); }
        let ack = command(&mut ws, frame).await;
        let id = ack["thread_id"].as_str().unwrap();
        let words = if let Some(question) = initial.filter(|s| !s.trim().is_empty()) {
            assert!(ack["turn_id"].is_string());
            assert_eq!(m.get_snapshot(id).unwrap().thread.title, "fixture");
            question
        } else {
            let snap = m.get_snapshot(id).unwrap();
            assert_eq!(snap.thread.title, "[브랜치] fixture");
            assert!(ack["turn_id"].is_null() && snap.thread.active_turn_id.is_none());
            assert_eq!(snap.thread.status, ThreadRunStatus::Idle);
            let users: Vec<_> = snap.items.iter().filter(|i| i.role == ChatRole::User).map(|i| (i.text.as_str(), i.turn_id.as_deref())).collect();
            assert_eq!(users, [("first ask", None)]);
            assert!(told(&f, Provider::Claude).is_empty());
            command(&mut ws, json!({"op":"send_turn","command_id":"next","thread_id":id,"prompt":"second ask"})).await;
            "second ask"
        };
        next_approval(&m, id).await;
        let sent = told(&f, Provider::Claude);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].matches("[User]\nfirst ask").count(), 1);
        assert!(sent[0].ends_with(&format!("[Assistant]\nearlier reply\n--- end of earlier conversation ---\n\n{words}")));
        assert!(!sent[0].contains("이전 대화에 이어서 계속 진행해 주세요."));
        server.abort();
        m.shutdown().await;
    }
}

#[tokio::test]
async fn only_an_explicit_desktop_fork_marks_a_waiting_copy() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("rollouts")).unwrap();
    let m = switching(&f);
    let past = Uuid::new_v4().to_string();
    let title = "한글".repeat(50);
    sessions::archive(Provider::Codex, &past, &title, &[("user", "question")]);
    let mut req = json!({
        "provider": "codex", "cwd": f.cwd(), "wait_for_prompt": true,
        "continue_from": { "provider": "codex", "session_id": past },
        "command_id": "attachment"
    });
    let create = async |body: &Value| m.create_thread_from(serde_json::from_value(body.clone()).unwrap()).await;
    let continued = create(&req).await.unwrap();
    assert!(!continued.title.starts_with("[브랜치]"));
    req["fork"] = json!(true);
    assert_eq!(create(&req).await.unwrap_err(), "command_id_conflict");
    req["command_id"] = json!("fork");
    let child = create(&req).await.unwrap();
    assert_eq!(child.title, format!("[브랜치] {title}").chars().take(80).collect::<String>());
    assert!(told(&f, Provider::Codex).is_empty());
    m.shutdown().await;
}

#[tokio::test]
async fn continue_from_waits_for_the_first_message_even_across_restart() {
    for reconnect in ["live", "restart", "reset"] {
        let f = Fixture::new();
        fs::create_dir(f.0.join("rollouts")).unwrap();
        let path = f.0.join("threads.json");
        let m = switching(&f).with_persistence(&path);
        let past = Uuid::new_v4().to_string();
        sessions::archive(Provider::Claude, &past, "지난 대화", &[("user", "first ask"), ("assistant", "마지막 답변")]);
        let req = serde_json::from_value(json!({
            "provider": "codex", "cwd": f.cwd(), "wait_for_prompt": true, "fork": true,
            "continue_from": { "provider": "claude", "session_id": past }
        })).unwrap();
        let t = m.create_thread_from(req).await.unwrap();
        let id = &t.thread_id;
        let check_idle = |m: &HarnessManager| {
            let snap = m.get_snapshot(id).unwrap();
            assert_eq!(snap.thread.title, "[브랜치] 지난 대화");
            assert!(!log(&f, "codex").iter().any(|r| r["method"] == "thread/name/set"));
            assert_eq!(snap.thread.status, ThreadRunStatus::Idle);
            assert!(snap.thread.active_turn_id.is_none());
            assert!(told(&f, Provider::Codex).is_empty());
            let history: Vec<_> = snap.items.iter().map(|i| (i.id.as_str(), i.role, i.text.as_str())).collect();
            assert_eq!(history, [("hist:0", ChatRole::User, "first ask"), ("hist:1", ChatRole::Assistant, "마지막 답변")]);
        };
        check_idle(&m);
        let m = if reconnect == "restart" {
            m.shutdown().await;
            f.manager().with_persistence(&path)
        } else {
            if reconnect == "reset" { m.reset_codex_runtime().await; }
            m
        };
        check_idle(&m);
        let snap = say(&m, id, "second ask").await;
        let native = snap.thread.native_resume_id.unwrap();
        assert_eq!(native == *id, reconnect == "live");
        assert!(!log(&f, "codex").iter().any(|r| r["method"] == "thread/resume"));
        assert!(snap.items.iter().any(|i| i.role == ChatRole::User && i.text == "second ask"));
        assert!(!snap.items.iter().any(|i| i.text.contains("--- earlier conversation ---")));
        m.shutdown().await;
        let m = f.manager().with_persistence(&path);
        assert_eq!(m.get_snapshot(id).unwrap().thread.native_resume_id, Some(native.clone()));
        say(&m, id, "third ask").await;
        let frames = log(&f, "codex");
        let resumed: Vec<_> = frames.iter().filter(|r| r["method"] == "thread/resume").map(|r| &r["params"]["threadId"]).collect();
        assert_eq!(resumed, [&json!(native)]);
        let names: Vec<_> = frames.iter().filter(|r| r["method"] == "thread/name/set").map(|r| &r["params"]).collect();
        assert_eq!(names, [&json!({"threadId":native,"name":"[브랜치] 지난 대화"})]);
        let sent = told(&f, Provider::Codex);
        assert_eq!(sent.len(), 2);
        assert!(sent[0].starts_with("This chat continues an earlier Claude Code conversation."), "{sent:?}");
        assert!(sent[0].contains("Title: 지난 대화\nFolder: /past/project\n"));
        assert_eq!(sent[0].matches("[User]\nfirst ask").count(), 1);
        assert!(sent[0].ends_with("[Assistant]\n마지막 답변\n--- end of earlier conversation ---\n\nsecond ask"));
        assert_eq!(sent[1], "third ask");
        m.shutdown().await;
    }
}

async fn waiting_fork(m: &HarnessManager, f: &Fixture, provider: Provider) -> String {
    let past = format!("past-{}", Uuid::new_v4());
    sessions::archive(Provider::Codex, &past, "fixture", &[("user", "first ask"), ("assistant", "earlier reply")]);
    m.create_thread_from(serde_json::from_value(json!({
        "provider": provider, "cwd": f.cwd(), "wait_for_prompt": true, "fork": true,
        "continue_from": { "provider": "codex", "session_id": past }
    })).unwrap()).await.unwrap().thread_id
}

#[tokio::test]
async fn waiting_fork_paths_and_codex_slash_text_keep_history_and_whitespace() {
    for (provider, prompt) in [
        (Provider::Claude, "  /Users/me/main.rs apply the plan"),
        (Provider::Antigravity, "/file.txt read this"),
        (Provider::Codex, " /code-review now"),
    ] {
        let f = Fixture::new();
        let m = switching(&f);
        let id = waiting_fork(&m, &f, provider).await;
        let snap = say(&m, &id, prompt).await;
        assert!(snap.items.iter().any(|i| i.text == prompt));
        say(&m, &id, "again").await;
        let sent = told(&f, provider);
        assert_eq!(sent[0].matches("[User]\nfirst ask").count(), 1);
        assert!(sent[0].ends_with(&format!("--- end of earlier conversation ---\n\n{prompt}")));
        assert_eq!(sent[1..], ["again"]);
        m.shutdown().await;
    }
}

#[tokio::test]
async fn codex_file_echo_shows_only_the_prompt_and_steers_have_no_files() {
    let f = Fixture::new();
    f.install("codex", &CODEX_ECHO.replace("    elif method == 'turn/interrupt':", r#"
    elif method == 'turn/steer':
        note('item/completed',turnId=turn,item=dict(id=turn+'s',type='userMessage',content=params['input']))
        note('item/completed',turnId=turn,item=dict(id=turn+'u',type='userMessage',content=[dict(type='text',text=text)]))
        emit(dict(id=r['id'],result=dict(turnId=turn)))
    elif method == 'turn/interrupt':"#));
    let m = f.manager();
    let id = waiting_fork(&m, &f, Provider::Codex).await;
    let file = Upload::new("notes.txt", b"details");
    let prompt = "\n[Attached file: example]\nhold";
    let turn = m.send_turn_with_attachments(&id, prompt, None, &[file.attachment()], "send").await.unwrap().turn_id;
    m.steer_turn(&id, &turn, "redirect", "steer").await.unwrap();
    let sent = told(&f, Provider::Codex);
    assert!(sent[0].starts_with("[Attached file: ") && sent[0].contains("earlier reply") && sent[0].ends_with(prompt));
    let snap = m.get_snapshot(&id).unwrap();
    let users: Vec<_> = snap.items.iter().filter(|i| i.role == ChatRole::User && i.turn_id.as_ref() == Some(&turn)).collect();
    assert_eq!(users.len(), 2);
    assert_eq!(users[0].text, prompt);
    assert_eq!(users[0].metadata["attachments"][0]["name"], "notes.txt");
    assert_eq!(users[1].text, "redirect");
    assert!(users[1].metadata.get("attachments").is_none());
    m.shutdown().await;
}

#[tokio::test]
async fn waiting_fork_runs_a_listed_command_with_a_dot_in_its_name() {
    for (provider, file) in [(Provider::Claude, ".claude/commands/speckit.plan.md"), (Provider::Antigravity, ".agents/workflows/speckit.plan.md")] {
        let f = Fixture::new();
        let file = f.0.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "Plan it").unwrap();
        let m = switching(&f);
        let id = waiting_fork(&m, &f, provider).await;
        for prompt in [" /speckit.plan now", "/notes.txt read this"] { say(&m, &id, prompt).await; }
        let sent = told(&f, provider);
        assert_eq!(sent[0], "/speckit.plan now");
        assert_eq!(sent[1].matches("[User]\nfirst ask").count(), 1);
        assert!(sent[1].ends_with("\n\n/notes.txt read this"));
        m.shutdown().await;
    }
}

#[tokio::test]
async fn waiting_fork_resumes_after_a_command_and_delivers_history_once() {
    for provider in [Provider::Claude, Provider::Antigravity, Provider::Codex] {
        for restart in [true, false] {
            let f = Fixture::new();
            fs::create_dir(f.0.join("rollouts")).unwrap();
            let path = f.0.join("threads.json");
            let mut m = switching(&f);
            if restart { m = m.with_persistence(&path); }
            let id = waiting_fork(&m, &f, provider).await;
            let prompt = if provider == Provider::Codex { "/review" } else { "  /team:check_2-a /file" };
            let native = say(&m, &id, prompt).await.thread.native_resume_id.unwrap();
            if provider == Provider::Codex {
                assert!(log(&f, "codex").iter().any(|r| r["method"] == "review/start"));
                assert!(told(&f, provider).is_empty());
            } else {
                assert_eq!(told(&f, provider), [prompt.trim_start()]);
            }
            if restart {
                m.shutdown().await;
                m = f.manager().with_persistence(&path);
            } else {
                assert!(m.reap_idle_thread(&id).await, "{provider:?}");
            }
            assert_eq!(say(&m, &id, "next").await.thread.native_resume_id.as_ref(), Some(&native));
            match provider {
                Provider::Claude => assert!(launches(&f, "claude").last().unwrap().contains(&format!("--resume={native}"))),
                Provider::Antigravity => assert!(launches(&f, "agy").last().unwrap().contains(&format!("--conversation={native}"))),
                Provider::Codex => assert!(log(&f, "codex").iter().any(|r| r["method"] == "thread/resume" && r["params"]["threadId"] == native)),
            }
            say(&m, &id, "again").await;
            let sent = told(&f, provider);
            let next = &sent[sent.len() - 2];
            assert_eq!(next.matches("[User]\nfirst ask").count(), 1);
            assert!(next.ends_with("\n\nnext"));
            assert_eq!(sent.last().unwrap(), "again");
            m.shutdown().await;
        }
    }
}

#[tokio::test]
async fn waiting_fork_recovers_copied_history_without_a_codex_rollout() {
    for route in ["legacy", "api", "api-restart"] {
        let f = Fixture::new();
        fs::create_dir(f.0.join("rollouts")).unwrap();
        let path = f.0.join("threads.json");
        let mut m = switching(&f).with_persistence(&path);
        let id = waiting_fork(&m, &f, Provider::Codex).await;
        if route == "legacy" {
            m.shutdown().await;
            m = f.manager().with_persistence(legacy_threads(&path));
        } else {
            enter_codex_api_mode(&m, &id).await;
            assert_eq!(m.get_snapshot(&id).unwrap().thread.native_resume_id, None);
            if route == "api-restart" {
                say(&m, &id, "api ask").await;
                m.shutdown().await;
                m = f.manager().with_persistence(&path);
            }
            m.update_settings(&id, ProviderSettings::default_for(Provider::Codex)).await.unwrap();
        }
        let native = say(&m, &id, "back").await.thread.native_resume_id.unwrap();
        assert_ne!(id, native);
        let frames = log(&f, "codex");
        assert_eq!(frames.iter().filter(|v| v["method"] == "thread/resume").count(), usize::from(route == "legacy"));
        assert_eq!(frames.iter().filter(|v| v["method"] == "thread/start").count(), 2);
        let sent = told(&f, Provider::Codex);
        assert_eq!(sent[0].matches("[User]\nfirst ask\n\n[Assistant]\nearlier reply").count(), 1);
        assert_eq!(sent[0].contains("api answer"), route == "api-restart");
        assert!(sent[0].ends_with("\n\nback"));
        m.shutdown().await;
    }
}

#[tokio::test]
async fn waiting_fork_defers_claude_side_questions_until_history_is_delivered() {
    let f = Fixture::new();
    f.install("claude", &CLAUDE_NATIVE.replace("if text=='/usage':", "if text.endswith('next'): result()\n        elif text=='/usage':"));
    let m = f.manager();
    let id = waiting_fork(&m, &f, Provider::Claude).await;
    let asks = || log(&f, "claude").iter().filter(|r| r["request"]["subtype"] == "side_question").count();
    assert_eq!(m.ask_side_question(&id, "what?", &[]).await.unwrap_err(), "side_question_unsupported");
    assert_eq!(asks(), 0);
    say(&m, &id, "next").await;
    assert_eq!(m.ask_side_question(&id, "what?", &[]).await.unwrap().response, "beside: what?");
    assert_eq!(asks(), 1);
    m.shutdown().await;
}

#[tokio::test]
async fn waiting_fork_can_open_an_idle_codex_side_chat_or_another_fork() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("rollouts")).unwrap();
    let m = switching(&f);
    let id = waiting_fork(&m, &f, Provider::Codex).await;
    m.update_settings(&id, codex(Some("on-request"), Some("read-only"))).await.unwrap();
    for (command, shared) in [("side", true), ("fork", false), ("fork", true)] {
        let parent = m.set_remote_shared(&id, shared).unwrap();
        let response = m.run_thread_command(&id, command, None).await.unwrap();
        let side = command == "side";
        assert_eq!(response.kind, if side { "side_forked" } else { "forked" });
        let child = response.thread.unwrap();
        assert_eq!(child.title, "[브랜치] fixture");
        assert_eq!((&child.settings, &child.cwd, child.remote_shared), (&parent.settings, &parent.cwd, !side && shared));
        assert_eq!(child.status, ThreadRunStatus::Idle);
        assert!(child.active_turn_id.is_none());
        assert_eq!(m.get_snapshot(&child.thread_id).unwrap().items, m.get_snapshot(&id).unwrap().items);
        let frames = log(&f, "codex");
        assert!(!frames.iter().any(|r| r["method"] == "thread/fork"));
        let start = frames.iter().rfind(|r| r["method"] == "thread/start").unwrap();
        assert_eq!(start["params"]["ephemeral"] == true, side);
        say(&m, &child.thread_id, "question").await;
        let sent = told(&f, Provider::Codex);
        assert!(sent.last().unwrap().ends_with("[Assistant]\nearlier reply\n--- end of earlier conversation ---\n\nquestion"));
    }
    say(&m, &id, "parent").await;
    let sent = told(&f, Provider::Codex);
    assert_eq!(sent.len(), 4);
    assert!(sent[3].contains("earlier reply") && !sent[3].contains("question"));
    m.shutdown().await;
}

#[tokio::test]
async fn waiting_fork_keeps_archive_and_live_times_across_another_fork() {
    let f = Fixture::new();
    let m = switching(&f);
    let past = format!("past-{}", Uuid::new_v4());
    let times = ["2025-01-01T12:00:00+09:00", "2025-01-01T03:01:00.500Z"];
    sessions::archive_timed(Provider::Claude, &past, "history", &[
        ("user", "first", Some(times[0])), ("assistant", "second", Some(times[1])),
        ("user", "third", None), ("assistant", "fourth", Some("invalid")),
    ]);
    let fork = async |provider: Provider, source: &str, target: Provider| {
        m.create_thread_from(serde_json::from_value(json!({
            "provider": target, "cwd": f.cwd(), "wait_for_prompt": true, "fork": true,
            "continue_from": { "provider": provider, "session_id": source }
        })).unwrap()).await.unwrap().thread_id
    };
    let before = chrono::Utc::now();
    let id = fork(Provider::Claude, &past, Provider::Antigravity).await;
    let live = say(&m, &id, "next").await;
    assert_eq!([live.items[0].timestamp.as_str(), live.items[1].timestamp.as_str()], times);
    for item in &live.items[2..4] {
        let time = chrono::DateTime::parse_from_rfc3339(&item.timestamp).unwrap().to_utc();
        assert!((before..=chrono::Utc::now()).contains(&time));
    }
    assert!(live.items.len() > 4);
    let child = fork(Provider::Antigravity, &id, Provider::Claude).await;
    let copy = m.get_snapshot(&child).unwrap();
    let messages = |s: &ThreadSnapshot| s.items.iter().filter(|i| i.kind == ChatItemKind::Message)
        .map(|i| (i.text.clone(), i.timestamp.clone())).collect::<Vec<_>>();
    assert_eq!(live.thread.title, "[브랜치] history");
    assert_eq!(copy.thread.title, live.thread.title);
    assert_eq!(messages(&copy), messages(&live));
    assert!(chrono::DateTime::parse_from_rfc3339(&copy.thread.updated_at).unwrap() >= before);
    let sent = told(&f, Provider::Antigravity);
    assert!(sent[0].ends_with("[User]\nfirst\n\n[Assistant]\nsecond\n\n[User]\nthird\n\n[Assistant]\nfourth\n--- end of earlier conversation ---\n\nnext"));
    m.shutdown().await;
}

#[tokio::test]
async fn codex_fork_retry_returns_the_original_child() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("rollouts")).unwrap();
    let m = switching(&f);
    let id = create(&m, &f, Provider::Codex).await;
    say(&m, &id, "first").await;
    m.set_remote_shared(&id, true).unwrap();
    let first = m.run_thread_command_once(&id, "fork", None, "fork-request").await.unwrap().thread.unwrap();
    assert!(first.remote_shared);
    m.set_remote_shared(&first.thread_id, false).unwrap();
    let retry = m.run_thread_command_once(&id, "fork", None, "fork-request").await.unwrap().thread.unwrap();
    assert_eq!(first.thread_id, retry.thread_id);
    assert!(!retry.remote_shared);
    let remote = m.with_remote_scope(true, true);
    assert_eq!(remote.run_thread_command_once(&id, "fork", None, "fork-request").await.unwrap_err(), "thread_not_found");
    assert_eq!(log(&f, "codex").iter().filter(|r| r["method"] == "thread/fork").count(), 1);
    let names: Vec<_> = log(&f, "codex").into_iter().filter(|r| r["method"] == "thread/name/set").map(|r| r["params"].clone()).collect();
    assert_eq!(first.title, "[브랜치] first");
    assert_eq!(m.get_snapshot(&id).unwrap().thread.title, "first");
    assert_eq!(names, [json!({"threadId":first.thread_id,"name":first.title})]);
    assert_eq!(m.list_threads().len(), 2);
    assert_eq!(m.run_thread_command_once(&id, "compact", None, "fork-request").await.unwrap_err(), "command_id_conflict");
    m.shutdown().await;
}

#[tokio::test]
async fn native_codex_fork_resumes_with_its_pending_handover_after_restart() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("rollouts")).unwrap();
    let path = f.0.join("threads.json");
    let m = switching(&f).with_persistence(&path);
    let id = create(&m, &f, Provider::Codex).await;
    say(&m, &id, "already known").await;
    switch(&m, &id, Provider::Claude).await;
    say(&m, &id, "new decision").await;
    switch(&m, &id, Provider::Codex).await;
    let child = m.run_thread_command(&id, "fork", None).await.unwrap().thread.unwrap().thread_id;
    m.shutdown().await;
    let m = f.manager().with_persistence(&path);
    assert_eq!(say(&m, &child, "next").await.thread.native_resume_id.as_ref(), Some(&child));
    assert!(log(&f, "codex").iter().any(|r| r["method"] == "thread/resume" && r["params"]["threadId"] == child));
    say(&m, &child, "again").await;
    let sent = told(&f, Provider::Codex);
    assert_eq!(sent[1].matches("[User]\nnew decision").count(), 1);
    assert!(!sent[1].contains("[User]\nalready known") && sent[1].ends_with("\n\nnext"));
    assert_eq!(sent[2], "again");
    m.shutdown().await;
}

#[tokio::test]
async fn claude_resume_fallback_delivers_history_once_after_restart() {
    let f = Fixture::new();
    f.install("claude", &CLAUDE_ECHO.replace("for r in frames():",
        "emit(dict(type='system',subtype='init',session_id=session,model='sonnet'))\nfor r in frames():"));
    let path = f.0.join("threads.json");
    let past = Uuid::new_v4().to_string();
    sessions::archive(Provider::Claude, &past, "Earlier", &[("user", "original request")]);
    fs::write(f.0.join("claude.forgot"), []).unwrap();
    let m = f.manager().with_persistence(&path);
    let gone = f.0.join(".claude/worktrees/merged").display().to_string();
    let thread = m.create_thread(Provider::Claude, Some(gone), Some(past), None, None, "resume").await.unwrap();
    until(&m, &thread.thread_id, |s| s.thread.native_resume_id.as_deref() == Some("cl-2")).await;
    m.shutdown().await;

    fs::remove_file(f.0.join("claude.forgot")).unwrap();
    let m = f.manager().with_persistence(&path);
    say(&m, &thread.thread_id, "continue").await;
    say(&m, &thread.thread_id, "next").await;
    let sent = told(&f, Provider::Claude);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].matches("[User]\noriginal request").count(), 1);
    assert!(sent[0].ends_with("\n\ncontinue"));
    assert_eq!(sent[1], "next");
    m.shutdown().await;
}

#[tokio::test]
async fn a_failed_first_write_can_be_retried_after_switching_to_claude() {
    let f = Fixture::new();
    let m = switching(&f);
    let id = create(&m, &f, Provider::Codex).await;
    say(&m, &id, "first ask").await;
    switch(&m, &id, Provider::Claude).await;
    fs::write(f.0.join("claude.drop"), []).unwrap();
    assert!(m.send_turn(&id, "follow up", None, "failed").await.is_err());
    let failed = m.get_snapshot(&id).unwrap();
    assert!(failed.thread.active_turn_id.is_none() && failed.thread.native_resume_id.is_none());
    let turn = failed.items.last().unwrap().turn_id.clone().unwrap();
    fs::remove_file(f.0.join("claude.drop")).unwrap();
    say(&m, &id, "follow up").await;
    let sent = told(&f, Provider::Claude);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("[User]\nfirst ask") && sent[0].ends_with("\n\nfollow up"));
    let ReplayResult::Events(events) = m.replay_since(&id, None, 0) else { panic!() };
    assert_eq!(events.iter().filter(|e| matches!(&e.payload, HarnessEventPayload::TurnCompleted { turn_id, .. } if turn_id == &turn)).count(), 1);
    m.shutdown().await;
}

#[tokio::test]
async fn continue_from_reopens_an_empty_claude_session_without_resume() {
    let f = Fixture::new();
    f.install("claude", &CLAUDE_ECHO.replace("for r in frames():",
        "emit(dict(type='system',subtype='init',session_id=session,model='sonnet'))\nfor r in frames():"));
    let path = f.0.join("threads.json");
    let m = f.manager().with_persistence(&path);
    let past = Uuid::new_v4().to_string();
    sessions::archive(Provider::Codex, &past, "지난 대화", &[("user", "first ask")]);
    let req = serde_json::from_value(json!({
        "provider": "claude", "cwd": f.cwd(), "wait_for_prompt": true,
        "continue_from": { "provider": "codex", "session_id": past }
    })).unwrap();
    let id = m.create_thread_from(req).await.unwrap().thread_id;
    until(&m, &id, |s| s.thread.native_resume_id.as_deref() == Some("cl-1")).await;
    m.shutdown().await;

    fs::write(f.0.join("claude.forgot"), []).unwrap();
    let m = f.manager().with_persistence(&path);
    fs::write(f.0.join("claude.drop"), []).unwrap();
    assert!(m.send_turn(&id, "second ask", None, "failed-write").await.is_err());
    assert!(m.get_snapshot(&id).unwrap().items.iter().any(|i| i.text == "second ask"));
    assert!(told(&f, Provider::Claude).is_empty());
    fs::remove_file(f.0.join("claude.drop")).unwrap();
    let snap = say(&m, &id, "second ask").await;
    assert_eq!(snap.thread.native_resume_id.as_deref(), Some("cl-2"));
    assert_eq!(launches(&f, "claude"), ["[]", "[]", "[]"]);
    let sent = told(&f, Provider::Claude);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].matches("[User]\nfirst ask").count(), 1);
    assert!(sent[0].ends_with("\n\nsecond ask"));
    m.shutdown().await;
}

#[tokio::test]
async fn live_continuation_checks_sharing_at_insertion_before_the_first_event() {
    for (target, close) in [(Provider::Codex, false), (Provider::Codex, true), (Provider::Claude, false)] {
        let f = Fixture::new();
        let m = switching(&f);
        let (script, pause) = if target == Provider::Codex { (CODEX_ECHO, "loaded.add(t)") } else { (CLAUDE_ECHO, "drop =") };
        f.install(target.as_str(), &script.replacen(pause, &format!(
            "import time\n        while not (root/'ready').exists(): time.sleep(.01)\n        {pause}"
        ), 1));
        let source = waiting_fork(&m, &f, Provider::Antigravity).await;
        if close { m.set_remote_shared(&source, false).unwrap(); }
        let req = serde_json::from_value(json!({
            "provider": target, "cwd": f.cwd(), "wait_for_prompt": true,
            "continue_from": { "provider": "antigravity", "session_id": source }
        })).unwrap();
        let (created, ()) = tokio::join!(m.create_thread_from(req), async {
            logged(&f, target.as_str(), |v| v["method"] == "thread/start" || v["request"]["subtype"] == "initialize").await;
            if close { m.close_thread(&source).await.unwrap(); }
            else { m.set_remote_shared(&source, false).unwrap(); }
            fs::write(f.0.join("ready"), []).unwrap();
        });
        let child = created.unwrap();
        let id = &child.thread_id;
        assert!(!child.remote_shared);
        assert!(m.get_snapshot(id).unwrap().items.iter().any(|i| i.text == "first ask"));
        assert!(m.with_remote_scope(true, true).get_snapshot(id).is_none());
        let ReplayResult::Events(events) = m.replay_since(id, None, 0) else { panic!() };
        let hidden = events.iter().position(|e| matches!(&e.payload, HarnessEventPayload::ThreadUpdated { thread } if !thread.remote_shared)).unwrap();
        if target == Provider::Codex { assert_eq!(hidden, 0); }
        assert!(!events[..hidden].iter().any(|e| matches!(e.payload, HarnessEventPayload::ItemUpserted { .. })));
        m.shutdown().await;
    }
}

#[tokio::test]
async fn live_continuations_use_visible_message_history_across_providers() {
    let f = Fixture::new();
    f.install("agy", &AGY_LOOSE.replace(
        "    if text == 'hold': continue",
        "    emit(dict(event='step_update',step_update=dict(step_index=1,thinking_delta='internal reasoning')))\n    if text == 'hold': continue",
    ));
    f.install("claude", &claude_fixture());
    f.install("codex", CODEX);
    let m = f.manager();
    let source = create(&m, &f, Provider::Antigravity).await;
    m.send_turn(&source, "Original question", None, "original")
        .await
        .unwrap();
    until(&m, &source, |s| s.thread.status == ThreadRunStatus::Idle).await;
    // If a live ID also names an archived session, its visibility and live content win.
    sessions::archive(
        Provider::Antigravity,
        &source,
        "outdated",
        &[("user", "archived text")],
    );
    let from = || {
        Some(ContinueFrom {
            provider: Provider::Antigravity,
            session_id: source.clone(),
        })
    };
    let device = m.with_remote_scope(true, true);
    m.set_remote_shared(&source, false).unwrap();
    assert!(!device.may_resume(Provider::Antigravity, &source));
    assert!(!device.may_resume(Provider::Antigravity, "agy-authoritative"));
    assert_eq!(
        device
            .create_thread_ext(
                Provider::Claude,
                f.cwd(),
                None,
                from(),
                None,
                None,
                "denied"
            )
            .await
            .unwrap_err(),
        "thread_not_found"
    );
    assert!(m.may_resume(Provider::Antigravity, &source));
    let fork = m
        .create_thread_ext(
            Provider::Codex,
            f.cwd(),
            None,
            from(),
            None,
            Some("Fork question".into()),
            "fork",
        )
        .await
        .unwrap();
    next_approval(&m, &fork.thread_id).await;
    assert!(!fork.remote_shared && device.get_snapshot(&fork.thread_id).is_none());
    let frames = log(&f, "codex");
    let turn = frames.iter().find(|v| v["method"] == "turn/start").unwrap();
    let prompt = turn["params"]["input"][0]["text"].as_str().unwrap();
    assert!(prompt.contains("[User]\nOriginal question\n\n[Assistant]\nok"));
    assert!(prompt.ends_with("\n\nFork question"));
    assert!(!prompt.contains("internal reasoning") && !prompt.contains("archived text"));

    m.set_remote_shared(&source, true).unwrap();
    assert!(device.may_resume(Provider::Antigravity, &source));
    let child = device
        .create_thread_ext(
            Provider::Claude,
            f.cwd(),
            None,
            from(),
            None,
            Some("Side question".into()),
            "btw",
        )
        .await
        .unwrap();
    next_approval(&m, &child.thread_id).await;
    let frames = log(&f, "claude");
    let turn = frames.iter().find(|v| v["type"] == "user").unwrap();
    let prompt = turn["message"]["content"][0]["text"].as_str().unwrap();
    assert!(prompt.starts_with("This chat continues an earlier Google Antigravity conversation."));
    assert!(prompt.contains("[User]\nOriginal question\n\n[Assistant]\nok"));
    assert!(prompt.ends_with("\n\nSide question"));
    assert_eq!(
        m.get_snapshot(&source)
            .unwrap()
            .items
            .iter()
            .filter(|i| i.role == ChatRole::User)
            .count(),
        1
    );
    m.shutdown().await;
}

#[tokio::test]
async fn a_chat_is_named_by_its_session_or_else_by_its_first_message() {
    let f = Fixture::new();
    let m = switching(&f);
    let title = |id: &str| m.get_snapshot(id).unwrap().thread.title;
    let open = async |p: Provider, resume: Option<&str>, prompt: Option<&str>| m
        .create_thread(p, f.cwd(), resume.map(Into::into), None, prompt.map(Into::into), &Uuid::new_v4().to_string()).await.unwrap().thread_id;
    for provider in [Provider::Claude, Provider::Antigravity, Provider::Codex] {
        let id = open(provider, None, None).await;
        assert_eq!(title(&id), provider.display_name());
        say(&m, &id, "\n  고쳐 줘 \nsecond line").await;
        assert_eq!(title(&id), "고쳐 줘");
        say(&m, &id, "something else").await;
        assert_eq!(title(&id), "고쳐 줘");
    }
    let id = open(Provider::Claude, None, None).await;
    say(&m, &id, "/usage").await;
    assert_eq!(title(&id), Provider::Claude.display_name());

    let session = format!("resumed-{}", Uuid::new_v4());
    sessions::archive(Provider::Claude, &session, "예전 세션", &[("user", "질문"), ("assistant", "답")]);
    for (resume, name) in [(session, "예전 세션"), (format!("unknown-{}", Uuid::new_v4()), "이어서 해 줘")] {
        let id = open(Provider::Claude, Some(&resume), Some("이어서 해 줘")).await;
        assert_eq!(title(&id), name);
        until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
    }
    m.shutdown().await;
}

#[tokio::test]
async fn a_resumed_chat_shows_its_history_title_and_native_id() {
    let f = Fixture::new();
    f.install("claude", &claude_fixture());
    let native = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
    f.install("codex", &CODEX.replace("t = 'thread-x'", &format!("t = '{native}'")));
    let m = f.manager();
    let session = format!("resumed-{}", Uuid::new_v4());
    sessions::archive(Provider::Claude, &session, "예전 세션", &[("user", "질문"), ("assistant", "답")]);

    // The worktree this chat ran in was removed after its branch merged.
    let gone = f.0.join(".claude/worktrees/merged").display().to_string();
    let fresh = m.create_thread(Provider::Claude, Some(gone.clone()), None, None, None, "fresh");
    assert_eq!(fresh.await.unwrap_err(), "cwd_not_found");
    let t = m
        .create_thread(Provider::Claude, Some(gone), Some(session.clone()), None, None, "resume")
        .await
        .unwrap();
    assert_eq!(t.cwd, f.cwd());
    assert_eq!(t.title, "예전 세션");
    let argv = fs::read_to_string(f.0.join("claude.argv")).unwrap();
    assert!(argv.contains(&format!(r#""--resume={session}""#)), "{argv}");
    let said: Vec<_> = m
        .get_snapshot(&t.thread_id)
        .unwrap()
        .items
        .into_iter()
        .filter(|i| i.id.starts_with("hist:"))
        .map(|i| (i.id, i.role, i.text, i.turn_id))
        .collect();
    assert_eq!(
        said,
        [
            ("hist:0".into(), ChatRole::User, "질문".into(), None),
            ("hist:1".into(), ChatRole::Assistant, "답".into(), None)
        ]
    );
    // The ID the CLI reported reaches clients on the thread itself.
    let ReplayResult::Events(events) = m.replay_since(&t.thread_id, None, 0) else {
        panic!()
    };
    assert!(events.iter().any(|e| matches!(&e.payload,
        HarnessEventPayload::ThreadUpdated { thread }
            if thread.native_resume_id.as_deref() == Some("session-authoritative"))));

    // The session archive names a Codex chat by its rollout file. Codex wants the UUID.
    let rollout = format!("rollout-2026-12-05T10-00-00-{native}");
    let t = m
        .create_thread(Provider::Codex, f.cwd(), Some(rollout), None, None, "rollout")
        .await
        .unwrap();
    assert_eq!(t.native_resume_id.as_deref(), Some(native));
    let resumed = log(&f, "codex").into_iter().find(|v| v["method"] == "thread/resume").unwrap();
    assert_eq!(resumed["params"]["threadId"], native);
    m.shutdown().await;
}

#[tokio::test]
async fn a_device_closes_a_shared_thread_over_the_socket_only_with_write() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    m.send_turn(&id, "hold", None, "hold").await.unwrap();
    let (revoke, _) = tokio::sync::broadcast::channel(4);
    let write = Arc::new(AtomicBool::new(true));
    let granted = write.clone();
    let (mut ws, server) = ws_connect(&m, move || {
        let granted = granted.clone();
        Some(harness::ws::WsDevice {
            id: "device".into(),
            revocations: revoke.subscribe(),
            scope: Box::new(move || {
                Some(harness::RemoteScope {
                    write: granted.load(Ordering::SeqCst),
                    approvals: false,
                })
            }),
        })
    })
    .await;
    let mut close = async |command: &str| {
        let frame = json!({"op":"close_thread","command_id":command,"thread_id":id});
        ws_send(&mut ws, frame).await;
        loop {
            // The capability probe may announce itself again in between.
            let reply = ws_recv(&mut ws).await;
            if reply["op"] != "hello" {
                assert_eq!(reply["op"], "command_ack");
                assert_eq!((&reply["command_id"], &reply["thread_id"]), (&json!(command), &json!(id)));
                return (reply["ok"].clone(), reply["error"].clone());
            }
        }
    };
    // What the desktop does not share is not there to close.
    m.set_remote_shared(&id, false).unwrap();
    assert_eq!(close("private").await, (json!(false), json!("thread_not_found")));
    m.set_remote_shared(&id, true).unwrap();
    write.store(false, Ordering::SeqCst);
    assert_eq!(close("read-only").await, (json!(false), json!("permission_denied")));
    assert!(m.get_snapshot(&id).is_some());
    write.store(true, Ordering::SeqCst);
    assert_eq!(close("write").await, (json!(true), Value::Null));
    assert!(m.get_snapshot(&id).is_none() && m.list_threads().is_empty());
    assert_eq!(close("write").await, (json!(true), Value::Null));
    server.abort();
    m.shutdown().await;
}

#[tokio::test]
async fn close_waits_for_turn_start_and_a_reopened_native_id_has_a_fresh_epoch() {
    let f = Fixture::new();
    f.install("codex", &CODEX.replace("        count += 1", r#"
        if prompt == 'hold':
            import time
            (root/'starting').touch()
            while not (root/'release').exists(): time.sleep(.005)
        count += 1"#));
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    let first = m.get_snapshot(&id).unwrap();
    let device = m.with_remote_scope(true, true);
    let start = m.send_turn(&id, "hold", None, "start");
    let close = async {
        timeout(Duration::from_secs(3), async {
            while !f.0.join("starting").exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        let close = device.close_thread(&id);
        tokio::pin!(close);
        assert!(timeout(Duration::from_millis(30), &mut close).await.is_err());
        m.set_remote_shared(&id, false).unwrap();
        fs::write(f.0.join("release"), []).unwrap();
        assert_eq!(close.await.unwrap_err(), "thread_not_found");
    };
    let (started, ()) = tokio::join!(start, close);
    let turn = started.unwrap().turn_id;
    assert_eq!(m.get_snapshot(&id).unwrap().thread.active_turn_id, Some(turn.clone()));
    m.set_remote_shared(&id, true).unwrap();
    device.close_thread(&id).await.unwrap();
    let interrupts: Vec<_> = log(&f, "codex").into_iter()
        .filter(|v| v["method"] == "turn/interrupt").collect();
    assert_eq!(interrupts.len(), 1);
    assert_eq!(interrupts[0]["params"]["turnId"], turn);

    let gone = f.0.join(".nocap-worktrees/merged/subdir").display().to_string();
    let reopened = m.create_thread(Provider::Codex, Some(gone), Some(id.clone()), None, None, "reopen").await.unwrap();
    assert_eq!(reopened.thread_id, id);
    assert_eq!(reopened.cwd, f.cwd());
    assert_ne!(reopened.epoch, first.epoch);
    assert!(matches!(m.replay_since(&id, Some(&first.epoch), first.seq),
        ReplayResult::HistoryExpired { epoch, .. } if epoch == reopened.epoch));
    assert_eq!(m.create_thread(Provider::Codex, f.cwd(), None, None, None, "create")
        .await.unwrap_err(), "thread_not_found");
    m.shutdown().await;
}

/// A repository with one commit, in a folder of the fixture's own.
fn git_repo(f: &Fixture) -> PathBuf {
    let repo = f.0.join("repo");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let run = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=nocap", "-c", "user.email=nocap@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(run.status.success(), "git {args:?}");
    };
    git(&["init", "--quiet"]);
    fs::write(repo.join("README.md"), "hello\n").unwrap();
    fs::create_dir(repo.join("tracked")).unwrap();
    fs::write(repo.join("tracked/file"), "fixture").unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "--no-verify", "-m", "init"]);
    repo.canonicalize().unwrap()
}

#[test]
fn worktree_status_create_remove_and_safety_guard() {
    use harness::worktree::{create_worktree, git_status, remove_worktree};
    let f = Fixture::new();
    let plain = git_status(f.0.to_str().unwrap());
    assert!(!plain.is_git_repo && plain.repo_root.is_none() && plain.worktrees.is_empty());
    assert_eq!(create_worktree(f.0.to_str().unwrap(), None).unwrap_err(), "not_a_git_repo");

    let repo = git_repo(&f);
    let wt = create_worktree(repo.to_str().unwrap(), Some("Refactor: the Inbox!")).unwrap();
    let path = PathBuf::from(&wt.path);
    assert_eq!(path.parent().unwrap(), repo.join(".nocap-worktrees"));
    let slug = path.file_name().unwrap().to_str().unwrap();
    assert!(slug.starts_with("refactor-the-inbox-") && slug.len() <= 32, "{slug}");
    assert_eq!(wt.branch, Some(format!("nocap/{slug}")));
    assert!(wt.is_nocap_managed && path.join("README.md").is_file());
    let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert!(exclude.lines().any(|line| line == "/.nocap-worktrees/"));
    let status = git_status(repo.to_str().unwrap());
    assert!(status.is_git_repo && !status.is_worktree);
    // The main repository stays spotless.
    assert_eq!(status.dirty_files, 0);
    assert_eq!(status.repo_root.as_deref(), repo.to_str());
    assert_eq!(status.worktrees.len(), 2);
    assert_eq!(status.worktrees[1], wt);
    assert!(git_status(&wt.path).is_worktree);

    // Neither the repository, nor its parent, nor a path that climbs out is ever removed.
    let climb = format!("{}/..", wt.path);
    for refused in [repo.to_str().unwrap(), f.0.to_str().unwrap(), "/", "~", climb.as_str()] {
        assert_eq!(remove_worktree(refused).unwrap_err(), "not_a_nocap_worktree", "{refused}");
    }
    assert!(repo.join("README.md").is_file() && path.is_dir());
    remove_worktree(&wt.path).unwrap();
    assert!(!path.exists());
    let status = git_status(repo.to_str().unwrap());
    assert_eq!((status.worktrees.len(), status.dirty_files), (1, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_can_start_in_a_worktree_of_its_own() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    let m = f.manager();
    let repo = git_repo(&f);
    let cwd = || Some(repo.display().to_string());
    let isolated = |cwd: Option<String>, command: &'static str| {
        m.create_thread_with_worktree(Provider::Codex, cwd, None, None, None, None, true, command)
    };
    // Outside a repository there is nothing to branch from, and no thread appears.
    assert_eq!(isolated(f.cwd(), "plain").await.unwrap_err(), "not_a_git_repo");
    assert_eq!(isolated(None, "nowhere").await.unwrap_err(), "not_a_git_repo");
    assert!(m.list_threads().is_empty());

    // A retried command gets the same thread, not a second worktree.
    let (a, b) = tokio::join!(isolated(cwd(), "isolated"), isolated(cwd(), "isolated"));
    let t = a.unwrap();
    assert_eq!(b.unwrap(), t);
    let ran_in = PathBuf::from(t.cwd.clone().unwrap());
    assert_eq!(ran_in.parent().unwrap(), repo.join(".nocap-worktrees"));
    assert!(ran_in.join("README.md").is_file());
    let status = harness::worktree::git_status(repo.to_str().unwrap());
    assert_eq!((status.worktrees.len(), status.dirty_files), (2, 0));
    assert!(status.worktrees[1].is_nocap_managed);
    assert!(status.worktrees[1].branch.as_deref().unwrap().starts_with("nocap/"));
    let started = log(&f, "codex");
    let start = started.iter().find(|r| r["method"] == "thread/start").unwrap();
    assert_eq!(start["params"]["cwd"], json!(t.cwd));

    // A chat that fails to start leaves no worktree behind.
    let broken = HarnessManager::with_binaries(
        f.0.join("missing"),
        f.0.join("missing"),
        f.0.join("missing"),
    );
    broken
        .create_thread_with_worktree(Provider::Codex, Some(repo.join("tracked").display().to_string()), None, None, None, None, true, "broken")
        .await
        .unwrap_err();
    assert_eq!(harness::worktree::git_status(repo.to_str().unwrap()).worktrees.len(), 2);
    broken.shutdown().await;
    m.shutdown().await;
}

#[tokio::test]
async fn remote_worktree_rechecks_checkout_symlinks_and_rolls_back_the_root() {
    let fixture = Fixture::new();
    let repo = git_repo(&fixture);
    let sensitive = fixture.0.join(".config");
    fs::create_dir(&sensitive).unwrap();
    let link = repo.join("component");
    std::os::unix::fs::symlink(&sensitive, &link).unwrap();
    for args in [vec!["add", "component"], vec!["-c", "user.name=Fixture", "-c",
        "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "commit", "-qm", "link"]] {
        assert!(std::process::Command::new("git").current_dir(&repo).args(args).status().unwrap().success());
    }
    fs::remove_file(&link).unwrap();
    fs::create_dir(&link).unwrap();
    let manager = HarnessManager::with_binaries("missing", "missing", "missing")
        .with_workspace_home(fixture.0.clone()).with_remote_scope(true, true);
    let result = manager.create_thread_with_worktree(Provider::Codex, Some(link.display().to_string()),
        None, None, None, None, true, "checkout").await;
    let err = result.unwrap_err();
    assert!(
        matches!(err.as_str(), "worktree_create_failed" | "remote_cwd_not_allowed"),
        "expected symlink escape rejection, got {err}"
    );
    assert_eq!(harness::worktree::git_status(repo.to_str().unwrap()).worktrees.len(), 1);
}

/// The folder the desktop uploads images to. The harness attaches from nowhere else.
fn upload_dir() -> PathBuf {
    let dir = std::env::temp_dir().join("nocap-attachments");
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => panic!("{e}"),
        _ => dir,
    }
}
/// A synthetic upload, removed again when the test is done with it.
struct Upload(PathBuf);
impl Upload {
    fn new(name: &str, bytes: &[u8]) -> Self {
        let path = upload_dir().join(format!("{}-{name}", Uuid::new_v4()));
        fs::write(&path, bytes).unwrap();
        Self(path)
    }
    fn attachment(&self) -> AttachmentRef {
        attachment(self.0.to_str().unwrap())
    }
    fn canonical(&self) -> String {
        self.0.canonicalize().unwrap().display().to_string()
    }
}
impl Drop for Upload {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.0));
    }
}
fn attachment(path: &str) -> AttachmentRef {
    AttachmentRef {
        path: path.into(),
        mime: None,
    }
}
/// The fixture logs a frame once it has read it, which is after the write returned.
async fn logged(f: &Fixture, name: &str, wanted: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..300 {
        let found = fs::read_to_string(f.0.join(format!("{name}.log")))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .rfind(|frame| wanted(frame));
        if let Some(frame) = found {
            return frame;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the {name} fixture never read the expected frame");
}

#[tokio::test]
async fn codex_runs_compact_review_fork_and_info_commands_natively() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    f.install("claude", &claude_fixture());
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    let run = async |command: &str, argument: Option<&str>| {
        m.run_thread_command(&id, command, argument).await
    };
    let sent = |method: &str| -> Vec<Value> {
        let frames = log(&f, "codex");
        let calls = frames.iter().filter(|r| r["method"] == method);
        calls.map(|r| r["params"].clone()).collect()
    };
    let stop = async |command: &str| {
        m.interrupt_turn(&id, None, command).await.unwrap();
        until(&m, &id, |s| s.thread.status == ThreadRunStatus::Idle).await
    };

    assert_eq!(run("teleport", None).await.unwrap_err(), "unknown_thread_command");
    let other = m
        .create_thread(Provider::Claude, f.cwd(), None, None, None, "claude")
        .await
        .unwrap();
    let elsewhere = m.run_thread_command(&other.thread_id, "compact", None).await;
    assert_eq!(elsewhere.unwrap_err(), "thread_command_unsupported");
    let reader = m.remote_only().run_thread_command(&id, "mcp", None).await;
    assert_eq!(reader.unwrap_err(), "permission_denied");
    // Codex has nothing to copy until a thread has run a turn.
    fs::write(f.0.join("nofork"), []).unwrap();
    assert_eq!(run("side", None).await.unwrap_err(), "side_requires_turn");
    fs::remove_file(f.0.join("nofork")).unwrap();

    let turn = m.send_turn(&id, "hold", None, "hold").await.unwrap();
    for command in ["compact", "/Review"] {
        assert_eq!(run(command, None).await.unwrap_err(), "turn_in_progress");
    }
    assert!(sent("thread/compact/start").is_empty() && sent("review/start").is_empty());

    // A side conversation opens beside a turn that is still running.
    let side = run("side", None).await.unwrap();
    assert_eq!((side.ok, side.kind.as_str(), &side.text), (true, "side_forked", &None));
    let child = side.thread.unwrap();
    let parent = m.get_snapshot(&id).unwrap().thread;
    assert_eq!(parent.active_turn_id.as_ref(), Some(&turn.turn_id));
    assert_eq!(child.title, parent.title);
    assert!(sent("thread/name/set").is_empty());
    assert_eq!(child.thread_id, "fork-1");
    assert_eq!(child.native_resume_id.as_deref(), Some("fork-1"));
    assert_eq!(
        (child.provider, &child.cwd, &child.settings, child.remote_shared),
        (Provider::Codex, &parent.cwd, &parent.settings, false)
    );
    assert_eq!(child.model.as_deref(), Some("m-fork"));
    assert_ne!(child.epoch, parent.epoch);
    assert_eq!((child.status, &child.active_turn_id), (ThreadRunStatus::Idle, &None));
    // An ephemeral side fork starts with an empty visible drawer so only side Q&A appears;
    // Codex keeps the parent conversation context server-side.
    let copy = m.get_snapshot("fork-1").unwrap();
    assert!(copy.items.is_empty());
    assert!(copy.thread.active_turn_id.is_none());
    let ReplayResult::Events(events) = m.replay_since("fork-1", None, 0) else {
        panic!()
    };
    assert!(matches!(&events[0].payload, HarnessEventPayload::ThreadUpdated { thread }
        if thread.thread_id == "fork-1"));
    assert!(m.list_threads().iter().any(|t| t.thread_id == "fork-1"));

    // A lasting fork copies the parent history (with running items interrupted) and inherits remote_shared.
    m.set_remote_shared(&id, false).unwrap();
    let fork = run("fork", None).await.unwrap();
    assert_eq!(fork.kind, "forked");
    let forked = fork.thread.unwrap();
    assert!(!forked.remote_shared);
    let forked_snap = m.get_snapshot(&forked.thread_id).unwrap();
    let shown: Vec<_> = forked_snap
        .items
        .iter()
        .map(|i| (i.id.as_str(), i.text.as_str(), i.status.as_deref()))
        .collect();
    assert_eq!(shown, [("u1", "earlier", None), ("a1", "partial", Some("interrupted"))]);
    assert!(m.with_remote_scope(true, true).get_snapshot(&forked.thread_id).is_none());
    m.set_remote_shared(&id, true).unwrap();
    assert_eq!(
        sent("thread/fork")[1..],
        [
            json!({"threadId":id,"ephemeral":true,"cwd":f.cwd()}),
            json!({"threadId":id,"ephemeral":false,"cwd":f.cwd()}),
        ]
    );
    // On a thread that has run, Codex's own refusal is what the caller reads.
    fs::write(f.0.join("nofork"), []).unwrap();
    assert_eq!(run("fork", None).await.unwrap_err(), "no rollout found for thread");
    stop("stop").await;

    let compact = run("compact", None).await.unwrap();
    let started = ThreadCommandResponse {
        ok: true,
        kind: "compacted".into(),
        thread: None,
        text: Some("Context compaction started.".into()),
    };
    assert_eq!(compact, started);
    assert_eq!(sent("thread/compact/start"), [json!({"threadId":id})]);
    let notices = |s: &ThreadSnapshot| -> Vec<(String, String)> {
        let cards = s.items.iter().filter(|i| i.kind == ChatItemKind::Artifact);
        cards.map(|i| (i.title.clone().unwrap_or_default(), i.text.clone())).collect()
    };
    let compacted = until(&m, &id, |s| {
        s.thread.active_turn_id.is_none() && notices(s).len() == 4
    })
    .await;
    let reroute = "Model rerouted from m to m-safe (highRiskCyberActivity)";
    let expected = [
        ("compact_boundary", "Conversation compacted"),
        ("model_rerouted", reroute),
        ("warning", "Heads up"),
        ("warning", "Bad config\nunknown key"),
    ];
    assert_eq!(notices(&compacted), expected.map(|(t, x)| (t.to_string(), x.to_string())));
    assert_eq!(compacted.thread.model.as_deref(), Some("m-safe"));
    assert_eq!(compacted.thread.status, ThreadRunStatus::Idle);
    // The compaction item itself is bookkeeping and stays out of the transcript.
    assert!(compacted.items.iter().all(|i| i.id != "compaction"));
    // A warning about the app-server itself reaches every thread it serves.
    let beside = until(&m, "fork-1", |s| !notices(s).is_empty()).await;
    let config = ("warning".to_string(), "Bad config\nunknown key".to_string());
    assert_eq!(notices(&beside), [config]);

    // A review runs as a turn of the thread, known from the reply alone.
    let review = run("review", None).await.unwrap();
    assert_eq!(review.kind, "review_started");
    assert_eq!(review.text.as_deref(), Some("Review started for uncommitted changes."));
    let reviewing = m.get_snapshot(&id).unwrap().thread;
    assert!(reviewing.active_turn_id.is_some());
    assert_eq!(reviewing.status, ThreadRunStatus::Running);
    stop("stop-review").await;
    let based = run("review", Some("  base:main ")).await.unwrap();
    assert_eq!(based.text.as_deref(), Some("Review started for changes against main."));
    stop("stop-based").await;
    assert_eq!(
        sent("review/start"),
        [
            json!({"threadId":id,"target":{"type":"uncommittedChanges"}}),
            json!({"threadId":id,"target":{"type":"baseBranch","branch":"main"}}),
        ]
    );

    let mcp = run("mcp", None).await.unwrap();
    assert_eq!((mcp.ok, mcp.kind.as_str()), (true, "info"));
    assert_eq!(
        mcp.text.as_deref(),
        Some("MCP servers (2)\n• github — 2 tools · auth: oAuth\n• files — 1 tool · auth: unsupported")
    );
    assert_eq!(sent("mcpServerStatus/list"), [json!({"threadId":id})]);
    let skills = run("skills", None).await.unwrap();
    assert_eq!(skills.kind, "info");
    assert_eq!(
        skills.text.as_deref(),
        Some("Skills (3)\n• $deploy — Ship it\n• $deploy-prod — Ship to prod\n• $retired — Old (disabled)")
    );
    assert_eq!(sent("skills/list"), [json!({"cwds":[f.cwd()]})]);
    m.shutdown().await;
}

#[tokio::test]
async fn attachments_are_validated_and_reach_each_provider_natively() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let f = Fixture::new();
    // These fixtures read the prompt wherever it stands among the input items.
    let any_prompt = CODEX
        .replace(
            "prompt=params['input'][0]['text']",
            "prompt=[i for i in params['input'] if i['type']=='text'][0]['text']",
        )
        .replace("if prompt=='hold': continue", "if prompt.startswith('hold'): continue");
    f.install("codex", &any_prompt);
    f.install("claude", &claude_fixture().replace("['content'][0]['text']", "['content'][-1]['text']"));
    f.install("agy", AGY_LOOSE);
    let m = f.manager();
    let open = async |provider: Provider| {
        let command = format!("{provider:?}");
        let made = m.create_thread(provider, f.cwd(), None, None, None, &command).await;
        made.unwrap().thread_id
    };
    let (codex_id, claude_id) = (open(Provider::Codex).await, open(Provider::Claude).await);
    let agy_id = open(Provider::Antigravity).await;
    let png = Upload::new("shot.png", b"\x89PNG synthetic fixture");
    let jpeg = Upload::new("photo.JPEG", b"synthetic jpeg fixture");
    for id in [&codex_id, &claude_id, &agy_id] {
        let before = m.get_snapshot(id).unwrap().items;
        for prompt in ["/status foo", "/remote-control"] {
            let error = m.send_turn_with_attachments(id, prompt, None, &[png.attachment()], prompt).await.unwrap_err();
            assert_eq!(error, "slash_attachments_unsupported");
        }
        assert_eq!(m.get_snapshot(id).unwrap().items, before);
    }

    // A client names a path on this Mac. Only a file of a known type in the upload folder is read.
    let outside = f.0.join("outside.png");
    fs::write(&outside, b"synthetic").unwrap();
    let link = upload_dir().join(format!("{}-link.png", Uuid::new_v4()));
    std::os::unix::fs::symlink(&png.0, &link).unwrap();
    let escape = upload_dir().join("..").join(f.0.file_name().unwrap()).join("outside.png");
    let program = Upload::new("tool.exe", b"not a known type");
    let huge = Upload::new("huge.png", b"");
    fs::File::options().write(true).open(&huge.0).unwrap().set_len(50 * 1024 * 1024 + 1).unwrap();
    let missing = upload_dir().join(format!("{}-missing.png", Uuid::new_v4()));
    let folder = upload_dir();
    let refused = [
        (outside.to_str().unwrap(), "attachment_not_allowed"),
        (link.to_str().unwrap(), "attachment_not_allowed"),
        (escape.to_str().unwrap(), "attachment_not_allowed"),
        (folder.to_str().unwrap(), "attachment_not_allowed"),
        ("shot.png", "attachment_not_allowed"),
        ("/etc/hosts", "attachment_not_allowed"),
        (program.0.to_str().unwrap(), "unsupported_image_type"),
        (huge.0.to_str().unwrap(), "attachment_too_large"),
        (missing.to_str().unwrap(), "attachment_not_found"),
    ];
    for (i, (path, error)) in refused.iter().enumerate() {
        for id in [&codex_id, &claude_id, &agy_id] {
            let command = format!("refused-{i}-{id}");
            let sent = m
                .send_turn_with_attachments(id, "look", None, &[attachment(path)], &command)
                .await;
            assert_eq!(sent.unwrap_err(), *error, "{path}");
        }
    }
    fs::remove_file(&link).unwrap();
    let many = vec![png.attachment(); 9];
    let crowd = m.send_turn_with_attachments(&claude_id, "look", None, &many, "many").await;
    assert_eq!(crowd.unwrap_err(), "too_many_attachments");
    // The socket carries attachments to the same check.
    m.probe_capabilities().await;
    let (mut ws, server) = ws_connect(&m, || None).await;
    assert_eq!(ws_recv(&mut ws).await["op"], "hello");
    let frame = json!({"op":"send_turn","command_id":"ws-image","thread_id":claude_id,
        "prompt":"look","attachments":[{"path":outside}]});
    ws_send(&mut ws, frame).await;
    let ack = ws_recv(&mut ws).await;
    assert_eq!((&ack["ok"], &ack["error"]), (&json!(false), &json!("attachment_not_allowed")));
    server.abort();
    // Nothing above started a turn or reached a CLI.
    for id in [&codex_id, &claude_id, &agy_id] {
        let snapshot = m.get_snapshot(id).unwrap();
        assert!(snapshot.thread.active_turn_id.is_none() && snapshot.items.is_empty());
    }
    assert!(log(&f, "codex").iter().all(|r| r["method"] != "turn/start"));
    assert!(log(&f, "claude").iter().all(|r| r["type"] != "user"));

    // Codex reads the image from disk itself, and is told which skill `$deploy` names.
    m.send_turn_with_attachments(&codex_id, "hold $deploy, not $retired", None, &[png.attachment()], "codex-image")
        .await
        .unwrap();
    let frames = log(&f, "codex");
    let start = frames.iter().rfind(|r| r["method"] == "turn/start").unwrap();
    assert_eq!(
        start["params"]["input"],
        json!([
            {"type":"localImage","path":png.canonical()},
            {"type":"text","text":"hold $deploy, not $retired"},
            {"type":"skill","name":"deploy","path":"/skills/deploy/SKILL.md"},
        ])
    );
    let listed = frames.iter().find(|r| r["method"] == "skills/list").unwrap();
    assert_eq!(listed["params"], json!({"cwds":[f.cwd()]}));

    // Claude gets each image as a base64 block in front of the text.
    let turn = m
        .send_turn_with_attachments(&claude_id, "hold", None, &[png.attachment(), jpeg.attachment()], "claude-image")
        .await
        .unwrap();
    let said = logged(&f, "claude", |frame| frame["type"] == "user").await;
    let block = |mime: &str, bytes: &[u8]| {
        json!({"type":"image","source":{"type":"base64","media_type":mime,"data":STANDARD.encode(bytes)}})
    };
    assert_eq!(
        said["message"]["content"],
        json!([
            block("image/png", b"\x89PNG synthetic fixture"),
            block("image/jpeg", b"synthetic jpeg fixture"),
            {"type":"text","text":"hold"},
        ])
    );
    // The transcript keeps the prompt as text and says what went with it.
    let snapshot = m.get_snapshot(&claude_id).unwrap();
    let user = snapshot.items.iter().find(|i| i.role == ChatRole::User).unwrap();
    assert_eq!((user.text.as_str(), user.turn_id.as_ref()), ("hold", Some(&turn.turn_id)));
    let described = |upload: &Upload, name: &str, mime: &str, bytes: &[u8]| {
        let id = upload.0.file_name().unwrap().to_str().unwrap();
        json!({"id":id,"path":upload.canonical(),"name":name,"mime":mime,"size":bytes.len(),"kind":"image"})
    };
    assert_eq!(
        user.metadata["attachments"],
        json!([
            described(&png, "shot.png", "image/png", b"\x89PNG synthetic fixture"),
            described(&jpeg, "photo.JPEG", "image/jpeg", b"synthetic jpeg fixture"),
        ])
    );

    // `agy` takes text alone, so it is told where the file is.
    m.send_turn_with_attachments(&agy_id, "look", None, &[png.attachment()], "agy-image").await.unwrap();
    let said = logged(&f, "agy", |frame| frame["event"] == "user").await;
    assert_eq!(
        said["message"]["content"],
        json!(format!("[Attached image: {} (shot.png, image/png, 22 bytes)]\nlook", png.canonical()))
    );
    m.shutdown().await;
}

const CLAUDE_NATIVE: &str = r#"
if sys.argv[1:]==['--version']:
    print('fixture 1.0')
    sys.exit(0)
def reply(r, **response):
    emit(dict(type='control_response',response=dict(subtype='success',request_id=r['request_id'],response=response)))
def refuse(r, error):
    emit(dict(type='control_response',response=dict(subtype='error',request_id=r['request_id'],error=error)))
def result():
    emit(dict(type='result',subtype='success',is_error=False,result='done',usage=dict(input_tokens=1,output_tokens=1)))
for r in frames():
    if r['type']=='control_request':
        req=r['request']
        kind=req['subtype']
        if kind=='initialize':
            emit(dict(type='system',subtype='init',session_id='session-native',model='sonnet',
                slash_commands=['help','usage','/vim','terminal-setup'],terminal_slash_commands=['vim','/terminal-setup']))
            reply(r)
        elif kind=='side_question':
            asked=req['question']
            if asked=='old cli?': refuse(r,'Unsupported control request subtype: side_question')
            elif asked=='broken?': refuse(r,'model overloaded')
            else: reply(r,response='beside: '+asked,synthetic=asked=='made up?',refusal_fallback=asked=='refused?')
        elif kind=='set_model': reply(r,model='claude-fable-5-2')
        else:
            reply(r)
            if kind=='interrupt': result()
    elif r['type']=='user':
        text=r['message']['content'][0]['text']
        if text=='/usage':
            emit(dict(type='system',subtype='local_command_output',uuid='out-1',content='Usage: 42% of the week'))
            emit(dict(type='system',subtype='local_command_output',content=[dict(type='text',text='second block')]))
            emit(dict(type='system',subtype='local_command_output',uuid='blank',content='  '))
            emit(dict(type='system',subtype='compact_boundary',uuid='boundary-1',compact_metadata=dict(trigger='manual',pre_tokens=1234)))
            result()
        elif text=='ask':
            rules=[dict(type='addRules',rules=[dict(toolName='Bash',ruleContent='git push')],behavior='allow',destination='session')]
            emit(dict(type='control_request',request_id='p1',request=dict(subtype='can_use_tool',tool_name='Bash',tool_use_id='p1',
                input=dict(command='git push'),permission_suggestions=rules,suppress_always_allow_rule=True)))
    elif r['type']=='control_response':
        assert r['response']['response']==dict(behavior='deny',message='User declined',interrupt=False), r
        result()
"#;

#[tokio::test]
async fn claude_shows_local_output_answers_beside_a_turn_and_changes_effort_live() {
    let f = Fixture::new();
    f.install("claude", CLAUDE_NATIVE);
    f.install("codex", CODEX);
    let m = f.manager();
    let id = create(&m, &f, Provider::Claude).await;
    let requests = |subtype: &str| -> Vec<Value> {
        let frames = log(&f, "claude");
        let asked = frames.iter().filter(|r| r["request"]["subtype"] == subtype);
        asked.map(|r| r["request"].clone()).collect()
    };

    // Commands that need the interactive terminal are not offered in a chat.
    assert_eq!(m.live_commands(Provider::Claude), ["help", "usage"]);
    let caps = m.probe_capabilities().await;
    for name in ["usage", "btw"] {
        assert!(caps[1].slash_commands.iter().any(|cmd| cmd == name), "{name}");
        assert!(caps[1].slash_command_entries.iter().any(|cmd| cmd.name == name), "{name}");
    }
    for name in ["vim", "terminal-setup", "side"] {
        assert!(caps[1].slash_commands.iter().all(|cmd| cmd != name), "{name}");
    }

    // What a local command prints is shown, and a compaction leaves a mark.
    let usage = m.send_turn(&id, "/usage", None, "usage").await.unwrap();
    let done = until(&m, &id, |s| s.thread.last_completed_seq.is_some()).await;
    let shown: Vec<_> = done
        .items
        .iter()
        .filter(|i| i.role == ChatRole::Assistant)
        .map(|i| (i.kind, i.text.as_str(), i.status.as_deref(), i.turn_id.as_ref()))
        .collect();
    let finished = (Some("completed"), Some(&usage.turn_id));
    assert_eq!(
        shown,
        [
            (ChatItemKind::Message, "Usage: 42% of the week", finished.0, finished.1),
            (ChatItemKind::Message, "second block", finished.0, finished.1),
            (ChatItemKind::Artifact, "Conversation compacted", finished.0, finished.1),
        ]
    );
    assert!(done.items.iter().any(|i| i.id == "out-1"));
    let boundary = done.items.iter().find(|i| i.id == "boundary-1").unwrap();
    assert_eq!(boundary.title.as_deref(), Some("compact_boundary"));
    assert_eq!(boundary.metadata["compact_metadata"]["pre_tokens"], 1234);

    // A side question is answered while the turn runs, and leaves the thread alone.
    let held = m.send_turn(&id, "hold", None, "hold").await.unwrap();
    let before = m.get_snapshot(&id).unwrap();
    let history = [SideExchange {
        question: "earlier?".into(),
        response: "yes".into(),
    }];
    let ask = || m.side_question_command(&id, "why?", &history, "side-1");
    // Drop the first HTTP caller after dispatch, before the CLI can answer.
    assert!(futures_util::FutureExt::now_or_never(ask()).is_none());
    let (answer, concurrent) = tokio::join!(ask(), ask());
    let plain = SideQuestionResponse {
        response: "beside: why?".into(),
        synthetic: false,
        fallback_notice: None,
    };
    assert_eq!(answer.unwrap(), plain);
    assert_eq!(concurrent.unwrap(), plain);
    assert_eq!(ask().await.unwrap(), plain);
    assert_eq!(m.side_question_command(&id, "why?", &[], "side-1").await.unwrap_err(), "command_id_conflict");
    assert_eq!(m.side_question_command(&id, "different?", &history, "side-1").await.unwrap_err(), "command_id_conflict");
    assert_eq!(
        requests("side_question"),
        [json!({"subtype":"side_question","question":"why?",
            "history":[{"question":"earlier?","response":"yes"}]})]
    );
    assert!(m.ask_side_question(&id, "made up?", &[]).await.unwrap().synthetic);
    let fallback = m.ask_side_question(&id, "refused?", &[]).await.unwrap();
    assert!(fallback.fallback_notice.is_some());
    // An older CLI does not know the request. The caller is told to fall back.
    let old = m.ask_side_question(&id, "old cli?", &[]).await;
    assert_eq!(old.unwrap_err(), "side_question_unsupported");
    let broken = m.ask_side_question(&id, "broken?", &[]).await;
    assert_eq!(broken.unwrap_err(), "model overloaded");
    assert_eq!(m.ask_side_question(&id, "  ", &[]).await.unwrap_err(), "empty_question");
    let reader = m.remote_only().ask_side_question(&id, "why?", &[]).await;
    assert_eq!(reader.unwrap_err(), "permission_denied");
    let codex = m
        .create_thread(Provider::Codex, f.cwd(), None, None, None, "codex")
        .await
        .unwrap();
    let elsewhere = m.ask_side_question(&codex.thread_id, "why?", &[]).await;
    assert_eq!(elsewhere.unwrap_err(), "side_question_unsupported");
    let after = m.get_snapshot(&id).unwrap();
    assert_eq!((after.seq, after.items.len()), (before.seq, before.items.len()));
    assert_eq!(after.thread.active_turn_id.as_ref(), Some(&held.turn_id));

    // Effort changes on the running CLI, even mid-turn, and the model it names is kept.
    let effort = ClaudeSettings {
        effort: Some("high".into()),
        ..Default::default()
    };
    m.update_settings(&id, ProviderSettings::Claude(effort.clone())).await.unwrap();
    assert_eq!(
        requests("apply_flag_settings"),
        [json!({"subtype":"apply_flag_settings","settings":{"effortLevel":"high"}})]
    );
    let model = ProviderSettings::Claude(ClaudeSettings {
        model: Some("fable".into()),
        ..effort
    });
    let updated = m.update_settings(&id, model.clone()).await.unwrap();
    assert_eq!(updated.model.as_deref(), Some("claude-fable-5-2"));
    assert_eq!(updated.settings, model);
    assert_eq!(updated.active_turn_id.as_ref(), Some(&held.turn_id));
    assert_eq!(requests("initialize").len(), 1);
    m.interrupt_turn(&id, None, "stop").await.unwrap();
    until(&m, &id, |s| s.thread.status == ThreadRunStatus::Idle).await;

    // The CLI rules out a standing grant, so the card offers none.
    m.send_turn(&id, "ask", None, "ask").await.unwrap();
    let approval = next_approval(&m, &id).await;
    assert!(approval.suppress_always_allow_rule);
    let options: Vec<_> = approval.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(options, ["accept", "decline", "cancel"]);
    assert_eq!(serde_json::to_value(&approval).unwrap()["suppress_always_allow_rule"], true);
    m.resolve_approval(&approval.approval_id, decision(&approval, "decline")).unwrap();
    until(&m, &id, |s| s.thread.status == ThreadRunStatus::Idle).await;
    m.shutdown().await;
}

#[tokio::test]
async fn inline_slash_commands_work_natively_and_guard_claude_tui_only() {
    let f = Fixture::new();
    f.install("claude", CLAUDE_NATIVE);
    f.install("codex", CODEX);
    let commands = f.0.join(".claude/commands");
    fs::create_dir_all(&commands).unwrap();
    fs::write(
        commands.join("fixture-project.md"),
        "Project-only slash command",
    )
    .unwrap();
    let m = f.manager();
    // /status, /help, /hooks, and /model must all answer inline without hitting the CLI
    // or returning Claude's headless "isn't available in this environment" error.
    let claude = m
        .create_thread(
            Provider::Claude,
            f.cwd(),
            None,
            Some(ProviderSettings::Claude(ClaudeSettings {
                model: Some("claude-fable-5-2".into()),
                effort: Some("high".into()),
                permission_mode: Some("acceptEdits".into()),
                ..Default::default()
            })),
            None,
            "claude-slash",
        )
        .await
        .unwrap();
    for (cmd, expected) in [
        ("/status", "## Claude Code Status"),
        ("/help", "/fixture-project"),
        ("/skills", "/fixture-project"),
        ("/memory", "interactive terminal-only command"),
        ("/status foo", "Usage: `/status`"),
        ("/help foo", "Usage: `/help`"),
        ("/skills foo", "Usage: `/skills`"),
        ("/hooks foo", "Usage: `/hooks`"),
        ("/hooks", "interactive terminal-only command"),
        ("/model", "Model"),
    ] {
        let before = m.get_snapshot(&claude.thread_id).unwrap();
        let receipt = m
            .send_turn(&claude.thread_id, cmd, None, cmd)
            .await
            .unwrap();
        assert!(
            receipt.turn_id.starts_with("local:"),
            "{cmd} should run inline"
        );
        let snap = m.get_snapshot(&claude.thread_id).unwrap();
        assert_eq!(snap.thread.status, ThreadRunStatus::Idle);
        assert_eq!(
            snap.thread.last_completed_seq,
            before.thread.last_completed_seq
        );
        let ReplayResult::Events(events) = m.replay_since(&claude.thread_id, None, before.seq)
        else {
            panic!("expected replay");
        };
        assert_eq!(events.len(), 2);
        for (event, (suffix, role)) in events
            .iter()
            .zip([("user", ChatRole::User), ("reply", ChatRole::Assistant)])
        {
            let HarnessEventPayload::ItemUpserted { item } = &event.payload else {
                panic!("unexpected slash event: {:?}", event.payload);
            };
            assert_eq!(item.id, format!("{}:{suffix}", receipt.turn_id));
            assert_eq!(item.role, role);
            assert!(event.turn_id.is_none() && item.turn_id.is_none());
            assert_eq!(item.status.as_deref(), Some("completed"));
        }
        let reply = snap
            .items
            .iter()
            .rev()
            .find(|i| i.role == ChatRole::Assistant)
            .expect("assistant reply");
        assert!(
            reply.text.contains(expected),
            "{cmd} reply missing {expected:?}: {}",
            reply.text
        );
        assert!(!reply.text.contains("isn't available in this environment"));
    }

    // Codex /status and /help also answer inline without spawning Codex.
    let codex = m
        .create_thread(Provider::Codex, f.cwd(), None, None, None, "codex-slash")
        .await
        .unwrap();
    let receipt = m
        .send_turn(&codex.thread_id, "/status", None, "codex-status")
        .await
        .unwrap();
    assert!(receipt.turn_id.starts_with("local:"));
    let snap = m.get_snapshot(&codex.thread_id).unwrap();
    let reply = snap
        .items
        .iter()
        .rev()
        .find(|i| i.role == ChatRole::Assistant)
        .unwrap();
    assert!(reply.text.contains("## OpenAI Codex Status"));
    m.send_turn(&codex.thread_id, "/help", None, "help")
        .await
        .unwrap();
    let items = m.get_snapshot(&codex.thread_id).unwrap().items;
    let help = &items.last().unwrap().text;
    assert!(help.contains("/status") && !help.contains("/plan"));
    for cmd in ["/side", "/fork"] {
        assert_eq!(
            m.send_turn(&codex.thread_id, cmd, None, cmd)
                .await
                .unwrap_err(),
            "use_thread_command"
        );
    }
    m.shutdown().await;
}

#[tokio::test]
async fn inline_slash_steering_preserves_the_active_turn_plan_and_diff() {
    let f = Fixture::new();
    f.install("claude", CLAUDE_NATIVE);
    f.install("codex", CODEX);
    let m = f.manager();
    for provider in [Provider::Claude, Provider::Codex] {
        let thread = m
            .create_thread(
                provider,
                f.cwd(),
                None,
                None,
                None,
                &format!("{provider:?}"),
            )
            .await
            .unwrap();
        let id = &thread.thread_id;
        let turn = m.send_turn(id, "hold", None, "hold").await.unwrap().turn_id;
        let steps = vec![PlanStep {
            step: "keep this step".into(),
            status: "pending".into(),
        }];
        m.publish_event(
            id,
            Some(&turn),
            HarnessEventPayload::PlanUpdated {
                explanation: None,
                steps: steps.clone(),
            },
        );
        m.publish_event(
            id,
            Some(&turn),
            HarnessEventPayload::DiffUpdated {
                diff: "+keep".into(),
            },
        );
        let before = m.get_snapshot(id).unwrap();
        m.steer_turn(id, &turn, "/status", "status").await.unwrap();
        let after = m.get_snapshot(id).unwrap();
        assert_eq!(after.thread.active_turn_id.as_deref(), Some(turn.as_str()));
        assert_eq!(
            after.thread.last_completed_seq,
            before.thread.last_completed_seq
        );
        assert_eq!(after.latest_plan, steps);
        assert_eq!(after.latest_diff.as_deref(), Some("+keep"));
        assert_eq!(after.items.len(), before.items.len() + 2);
        assert!(after.items.last().unwrap().text.contains("Status"));
        if provider == Provider::Codex {
            for cmd in ["/compact", "/review changes"] {
                assert_eq!(
                    m.steer_turn(id, &turn, cmd, cmd).await.unwrap_err(),
                    "turn_in_progress"
                );
            }
        }
        // The interrupt round trip ensures the provider has consumed all preceding input.
        m.interrupt_turn(id, Some(&turn), "interrupt")
            .await
            .unwrap();
        let frames = log(
            &f,
            if provider == Provider::Claude {
                "claude"
            } else {
                "codex"
            },
        );
        assert!(!frames.iter().any(
            |v| v["method"] == "turn/steer" || v["message"]["content"][0]["text"] == "/status"
        ));
    }
    m.shutdown().await;
}

#[tokio::test]
async fn inline_slash_antigravity_guards_and_quota_alias() {
    let f = Fixture::new();
    f.install("agy", AGY_LOOSE);
    let m = f.manager();
    let id = create(&m, &f, Provider::Antigravity).await;
    for (prompt, expected) in [
        ("/mcp", "Antigravity terminal"),
        ("/plugins", "Antigravity terminal"),
        ("/cs needle", "Antigravity terminal"),
        ("/search needle", "Antigravity terminal"),
        ("/context", "Antigravity terminal"),
        ("/credits", "Antigravity terminal"),
        ("/copy 2", "Antigravity terminal"),
        ("/quota", "Antigravity Usage"),
        ("/usage foo", "Usage: `/usage`"),
    ] {
        let receipt = m.send_turn(&id, prompt, None, prompt).await.unwrap();
        let items = m.get_snapshot(&id).unwrap().items;
        let reply = items.last().unwrap();
        assert_eq!(reply.id, format!("{}:reply", receipt.turn_id));
        assert!(reply.text.contains(expected), "{}", reply.text);
    }
    assert!(!f.0.join("agy.log").exists());
    m.shutdown().await;
}

#[tokio::test]
async fn inline_slash_continuation_delivers_usage_before_preamble() {
    let f = Fixture::new();
    f.install("claude", CLAUDE_NATIVE);
    let m = f.manager();
    let past = format!("past-{}", Uuid::new_v4());
    sessions::archive(
        Provider::Claude,
        &past,
        "fixture",
        &[("assistant", "remember me")],
    );
    let thread = m
        .create_thread_ext(
            Provider::Claude,
            f.cwd(),
            None,
            Some(ContinueFrom {
                provider: Provider::Claude,
                session_id: past,
            }),
            None,
            Some("  /usage".into()),
            "continue",
        )
        .await
        .unwrap();
    let id = &thread.thread_id;
    let frame = logged(&f, "claude", |v| v["type"] == "user").await;
    assert_eq!(frame["message"]["content"][0]["text"], "/usage");
    until(&m, id, |s| s.thread.active_turn_id.is_none()).await;
    m.send_turn(id, "carry on", None, "next").await.unwrap();
    let frame = logged(&f, "claude", |v| {
        v["message"]["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.ends_with("carry on"))
    })
    .await;
    assert!(
        frame["message"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("remember me")
    );
    m.shutdown().await;
}

#[tokio::test]
async fn inline_slash_codex_rpc_errors_and_native_compaction() {
    let f = Fixture::new();
    f.install("codex", &CODEX.replace("    assert initialized", r#"    assert initialized
    if method in ('thread/compact/start', 'review/start', 'mcpServerStatus/list') and (root/'refuse').exists():
        emit(dict(id=r['id'],error=dict(message='fixture refusal')))
        continue"#));
    let m = f.manager();
    let id = create(&m, &f, Provider::Codex).await;
    fs::write(f.0.join("refuse"), []).unwrap();
    for cmd in ["/mcp", "/review changes", "/compact"] {
        assert_eq!(
            m.send_turn(&id, cmd, None, cmd).await.unwrap_err(),
            "fixture refusal"
        );
        assert!(m.get_snapshot(&id).unwrap().items.is_empty());
    }
    for cmd in ["/mcp foo", "/compact foo", "/usage foo"] {
        m.send_turn(&id, cmd, None, cmd).await.unwrap();
        assert!(
            m.get_snapshot(&id)
                .unwrap()
                .items
                .last()
                .unwrap()
                .text
                .contains("takes no arguments")
        );
    }
    fs::remove_file(f.0.join("refuse")).unwrap();
    let seq = m.get_snapshot(&id).unwrap().seq;
    let receipt = m.send_turn(&id, "/compact", None, "retry").await.unwrap();
    until(&m, &id, |s| s.thread.last_completed_seq.is_some()).await;
    let ReplayResult::Events(events) = m.replay_since(&id, None, seq) else {
        panic!("expected replay")
    };
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    let mut local_items = Vec::new();
    for event in &events {
        match &event.payload {
            HarnessEventPayload::TurnStarted { turn_id, .. } => starts.push(turn_id),
            HarnessEventPayload::TurnCompleted { turn_id, .. } => ends.push(turn_id),
            HarnessEventPayload::ItemUpserted { item } if item.id.starts_with("local:") => {
                local_items.push(item)
            }
            _ => {}
        }
    }
    assert_eq!(starts.len(), 1);
    assert_eq!(ends, starts);
    assert_ne!(starts[0], &receipt.turn_id);
    assert_eq!(local_items.len(), 1);
    assert_eq!(local_items[0].id, format!("{}:reply", receipt.turn_id));
    assert_eq!(local_items[0].role, ChatRole::Assistant);
    assert!(local_items[0].turn_id.is_none());
    m.shutdown().await;
}

#[tokio::test]
async fn remote_device_cannot_enable_claude_api_credit_mode() {
    let f = Fixture::new();
    f.install("claude", &claude_fixture());
    let m = f.manager();
    let api_settings = ProviderSettings::Claude(ClaudeSettings {
        permission_mode: Some("default".into()),
        api_credit_account_id: Some("auto".into()),
        ..Default::default()
    });
    // Even a remote device with write + approvals scopes is blocked from creating an API-credit Claude thread.
    let remote = m.with_remote_scope(true, true);
    let err = remote
        .create_thread(
            Provider::Claude,
            Some(f.0.display().to_string()),
            None,
            Some(api_settings.clone()),
            None,
            "remote-api-create",
        )
        .await
        .unwrap_err();
    assert_eq!(err, "api_credit_mode_desktop_only");

    // And a remote device cannot switch an existing shared subscription thread into API-credit mode.
    let id = create(&m, &f, Provider::Claude).await;
    m.set_remote_shared(&id, true).unwrap();
    let err = remote
        .update_settings(&id, api_settings)
        .await
        .unwrap_err();
    assert_eq!(err, "api_credit_mode_desktop_only");
    m.shutdown().await;
}

#[tokio::test]
async fn claude_api_credit_mode_switches_cleanly_on_idle_and_revokes_session() {
    let f = Fixture::new();
    f.install(
        "claude",
        &claude_fixture().replace(
            "            emit(dict(type='system'",
            "            (root/'claude.env').write_text(json.dumps({k: os.environ.get(k) for k in ['ANTHROPIC_API_KEY','ANTHROPIC_BASE_URL','CLAUDE_CODE_OAUTH_TOKEN']}))\n            emit(dict(type='system'",
        ),
    );
    let m = f.manager();
    let revoked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let revoked_c = Arc::clone(&revoked);
    m.set_claude_api_hooks(
        Arc::new(|_tid, selector| {
            Box::pin(async move {
                Ok(harness::ClaudeApiLaunchEnv {
                    account_id: if selector == "auto" {
                        "claude-1".into()
                    } else {
                        selector
                    },
                    api_key_or_token: "nocap_sess_ephemeral_test_token".into(),
                    base_url: Some("http://127.0.0.1:4747/v1/anthropic".into()),
                    tracked_by_proxy: true,
                })
            })
        }),
        Arc::new(|_, _, _, _, _| {}),
        Arc::new(move |tid| {
            revoked_c.lock().unwrap().push(tid);
        }),
    );

    // Start in subscription mode, then switch to API Credit Mode while idle (no restart_required error!).
    let id = create(&m, &f, Provider::Claude).await;
    let first_pid = fs::read_to_string(f.0.join("claude.pid")).unwrap();
    m.update_settings(
        &id,
        ProviderSettings::Claude(ClaudeSettings {
            api_credit_account_id: Some("auto".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    exited(&first_pid).await;
    // Next turn relaunches `claude` cleanly with ONLY the ephemeral session proxy token + local base URL.
    m.send_turn(&id, "hold", None, "api-turn").await.unwrap();
    let env_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(f.0.join("claude.env")).unwrap()).unwrap();
    assert_eq!(
        env_json["ANTHROPIC_API_KEY"].as_str(),
        Some("nocap_sess_ephemeral_test_token")
    );
    assert_eq!(
        env_json["ANTHROPIC_BASE_URL"].as_str(),
        Some("http://127.0.0.1:4747/v1/anthropic")
    );
    assert!(env_json["CLAUDE_CODE_OAUTH_TOKEN"].is_null());

    // Closing the thread revokes its ephemeral session proxy token.
    m.close_thread(&id).await.unwrap();
    assert!(revoked.lock().unwrap().contains(&id));
    m.shutdown().await;
}

/// CLIs that answer every message at once and keep their session, for chats that move between them.
const CODEX_ECHO: &str = r#"
t, n = 'cx-1', 0
rollouts = root/'rollouts'
loaded = set()
for r in frames():
    method, params = r.get('method'), r.get('params', {})
    if method == 'initialize': emit(dict(id=r['id'],result={}))
    elif method == 'thread/start' and params.get('ephemeral') and not rollouts.exists():
        emit(dict(id=r['id'],result=dict(thread=dict(id='defaults'),model='default-model')))
    elif method == 'thread/unsubscribe': emit(dict(id=r['id'],result={}))
    elif method == 'thread/name/set': emit(dict(id=r['id'],result={}))
    elif method in ('skills/list','mcpServerStatus/list'): emit(dict(id=r['id'],result=dict(data=[])))
    elif method in ('thread/start','thread/resume'):
        if rollouts.exists(): t = params['threadId'] if method == 'thread/resume' else f'cx-{os.getpid()}-{len(loaded)}'
        if method == 'thread/resume' and ((root/'codex.forgot').exists() or (rollouts.exists() and not (rollouts/t).exists())):
            emit(dict(id=r['id'],error=dict(code=-32600,message='no rollout found for thread id '+params['threadId'])))
            continue
        if (root/'codex.forgot').exists(): t = 'cx-2'
        loaded.add(t)
        emit(dict(id=r['id'],result=dict(thread=dict(id=t),model='m')))
    elif method == 'thread/fork':
        if not (rollouts/params['threadId']).exists():
            emit(dict(id=r['id'],error=dict(code=-32600,message='no rollout found for thread')))
            continue
        t = f'fork-{len(loaded)}'
        loaded.add(t)
        (rollouts/t).touch()
        history = [dict(id='old',items=[dict(id='a1',type='agentMessage',text='earlier reply')])]
        emit(dict(id=r['id'],result=dict(thread=dict(id=t,turns=history),model='m')))
    elif method == 'review/start':
        t = params['threadId']
        (rollouts/t).touch()
        emit(dict(method='turn/started',params=dict(threadId=t,turn=dict(id='review'))))
        emit(dict(id=r['id'],result=dict(reviewThreadId=t,turn=dict(id='review',status='inProgress'))))
        emit(dict(method='turn/completed',params=dict(threadId=t,turn=dict(id='review',status='completed'))))
    elif method == 'turn/start':
        t = params['threadId']
        assert t in loaded, t
        if rollouts.exists(): (rollouts/t).touch()
        n += 1
        turn, text = f'{os.getpid()}-{n}', params['input'][0]['text']
        note = lambda m, **p: emit(dict(method=m,params=dict(threadId=t,**p)))
        emit(dict(id=r['id'],result=dict(turn=dict(id=turn,status='inProgress'))))
        note('turn/started',turn=dict(id=turn))
        note('item/completed',turnId=turn,item=dict(id=turn+'u',type='userMessage',content=[dict(type='text',text=text)]))
        if text.endswith('hold'): continue
        note('item/completed',turnId=turn,item=dict(id=turn+'a',type='agentMessage',text='codex: '+text.splitlines()[-1]))
        note('turn/completed',turn=dict(id=turn,status='completed'))
    elif method == 'turn/interrupt':
        emit(dict(id=r['id'],result={}))
        note('turn/completed',turn=dict(id=turn,status='interrupted'))
"#;
const CLAUDE_ECHO: &str = r#"
if sys.argv[1:]==['--version']: print('fixture 1.0'); sys.exit(0)
resumed = [a for a in sys.argv if a.startswith('--resume=')]
with (root/'claude.argv').open('a') as launches: launches.write(json.dumps(resumed) + '\n')
if (root/'claude.broken').exists() or (resumed and (root/'claude.forgot').exists()):
    sys.stderr.write('No conversation found with session ID'); sys.exit(1)
session, n = ('cl-2' if (root/'claude.forgot').exists() else 'cl-1'), 0
for r in frames():
    if r['type'] == 'control_request':
        drop = (root/'claude.drop').exists()
        if drop: os.close(0)
        emit(dict(type='control_response',response=dict(subtype='success',request_id=r['request_id'],response={})))
        if drop: import time; time.sleep(10)
    elif r['type'] == 'user':
        n += 1
        emit(dict(type='system',subtype='init',session_id=session,model='sonnet'))
        text = 'claude: ' + r['message']['content'][0]['text'].splitlines()[-1]
        emit(dict(type='assistant',message=dict(id=f'{os.getpid()}-{n}',content=[dict(type='text',text=text)])))
        emit(dict(type='result',subtype='success',is_error=False,result=text,usage=dict(input_tokens=6,output_tokens=2)))
"#;
fn switching(f: &Fixture) -> HarnessManager {
    f.install("codex", CODEX_ECHO);
    f.install("claude", CLAUDE_ECHO);
    f.install("agy", AGY_LOOSE);
    f.manager()
}
async fn say(m: &HarnessManager, id: &str, text: &str) -> ThreadSnapshot {
    m.send_turn(id, text, None, &Uuid::new_v4().to_string()).await.unwrap();
    until(m, id, |s| s.thread.active_turn_id.is_none()).await
}
async fn switch(m: &HarnessManager, id: &str, to: Provider) -> HarnessThreadSummary {
    m.switch_cli(id, to, None, &Uuid::new_v4().to_string()).await.unwrap()
}
/// What each CLI was sent, in order.
fn told(f: &Fixture, p: Provider) -> Vec<String> {
    let text = |v: &Value| match p {
        Provider::Codex => (v["method"] == "turn/start").then(|| v["params"]["input"][0]["text"].clone()),
        Provider::Claude => (v["type"] == "user").then(|| v["message"]["content"][0]["text"].clone()),
        Provider::Antigravity => Some(v["message"]["content"].clone()),
    };
    let name = match p { Provider::Codex => "codex", Provider::Claude => "claude", Provider::Antigravity => "agy" };
    log(f, name).iter().filter_map(text).map(|t| t.as_str().unwrap().to_owned()).collect()
}
fn launches(f: &Fixture, name: &str) -> Vec<String> {
    fs::read_to_string(f.0.join(format!("{name}.argv"))).unwrap().lines().map(str::to_owned).collect()
}

#[tokio::test]
async fn a_chat_moves_between_clis_and_each_resumes_its_own_session() {
    const NEW: &str = "You are taking over this chat from another assistant.";
    const BACK: &str = "Another assistant carried this chat on since your last turn.";
    let f = Fixture::new();
    let m = switching(&f);
    let id = create(&m, &f, Provider::Antigravity).await;
    say(&m, &id, "first ask").await;

    // Only the switch itself changes the CLI, and only on this computer.
    let to_codex = ProviderSettings::default_for(Provider::Codex);
    assert_eq!(m.update_settings(&id, to_codex.clone()).await.unwrap_err(), "settings_provider_mismatch");
    assert_eq!(m.send_turn(&id, "x", Some(to_codex.clone()), "stale").await.unwrap_err(), "settings_provider_mismatch");
    assert_eq!(m.with_remote_scope(true, true).switch_cli(&id, Provider::Codex, None, "phone").await.unwrap_err(), "forbidden");
    assert_eq!(m.switch_cli(&id, Provider::Claude, Some(to_codex), "mixed").await.unwrap_err(), "settings_provider_mismatch");
    let paid = ProviderSettings::Codex(CodexSettings { api_credit_account_id: Some("auto".into()), ..Default::default() });
    assert_eq!(m.switch_cli(&id, Provider::Codex, Some(paid), "paid").await.unwrap_err(), "unsupported_in_api_mode");

    // A CLI that is new to the chat is told all of it, once, and the chat shows only what was typed.
    let t = switch(&m, &id, Provider::Codex).await;
    assert_eq!((t.thread_id.as_str(), t.provider, t.native_resume_id.as_deref()), (id.as_str(), Provider::Codex, None));
    let snap = say(&m, &id, "second ask").await;
    say(&m, &id, "third ask").await;
    let sent = told(&f, Provider::Codex);
    assert!(sent[0].starts_with(NEW) && sent[0].ends_with("\n\nsecond ask"), "{}", sent[0]);
    assert!(sent[0].contains("[User]\nfirst ask\n\n[Assistant]\nok\n--- end"), "{}", sent[0]);
    assert_eq!(sent[1], "third ask");
    assert_eq!((snap.thread.thread_id.as_str(), snap.thread.native_resume_id.as_deref()), (id.as_str(), Some("cx-1")));
    let shown: Vec<_> = snap.items.iter().map(|i| i.text.as_str()).collect();
    assert_eq!(shown, ["first ask", "ok", "Google Antigravity → OpenAI Codex", "second ask", "codex: second ask"]);
    let left: Vec<_> = snap.thread.cli_sessions.iter().map(|s| (s.provider, s.native_resume_id.as_deref())).collect();
    assert_eq!(left, [(Provider::Antigravity, Some("agy-authoritative"))]);

    // The session a CLI left in the chat still belongs to the chat.
    assert!(m.has_native_session(Provider::Antigravity, "agy-authoritative", None));
    let twice = m.create_thread(Provider::Antigravity, f.cwd(), Some("agy-authoritative".into()), None, None, "twice").await;
    assert_eq!(twice.unwrap_err(), "thread_already_open");
    m.set_remote_shared(&id, false).unwrap();
    assert!(!m.with_remote_scope(true, true).may_resume(Provider::Antigravity, "agy-authoritative"));

    // Back on Antigravity: its own session, and only what it missed.
    let t = switch(&m, &id, Provider::Antigravity).await;
    assert_eq!(t.native_resume_id.as_deref(), Some("agy-authoritative"));
    say(&m, &id, "fourth ask").await;
    assert!(launches(&f, "agy").last().unwrap().contains("--conversation=agy-authoritative"));
    let sent = told(&f, Provider::Antigravity);
    let missed = sent.last().unwrap();
    assert!(missed.starts_with(BACK) && missed.ends_with("\n\nfourth ask"), "{missed}");
    assert!(missed.contains("second ask") && missed.contains("codex: third ask") && !missed.contains("[User]\nfirst ask"), "{missed}");

    // And back on Codex, whose session ID is not the chat's.
    switch(&m, &id, Provider::Codex).await;
    say(&m, &id, "fifth ask").await;
    let sent = told(&f, Provider::Codex);
    let missed = sent.last().unwrap();
    assert!(missed.starts_with(BACK) && missed.contains("fourth ask") && !missed.contains("third ask"), "{missed}");
    assert!(log(&f, "codex").iter().any(|r| r["method"] == "thread/resume" && r["params"]["threadId"] == "cx-1"));

    // A detour in which nothing was said leaves one marker and nothing to hand over.
    switch(&m, &id, Provider::Claude).await;
    let before = m.get_snapshot(&id).unwrap().items.len();
    switch(&m, &id, Provider::Codex).await;
    let snap = m.get_snapshot(&id).unwrap();
    assert_eq!(snap.items.len(), before);
    assert_eq!(snap.items.last().unwrap().metadata, json!({"type":"cli_switch","from":"codex","to":"codex"}));
    say(&m, &id, "sixth ask").await;
    assert_eq!(told(&f, Provider::Codex).last().unwrap(), "sixth ask");

    m.send_turn(&id, "hold", None, "hold").await.unwrap();
    assert_eq!(m.switch_cli(&id, Provider::Claude, None, "busy").await.unwrap_err(), "turn_active");
    m.interrupt_turn(&id, None, "stop").await.unwrap();
    m.shutdown().await;
}

#[tokio::test]
async fn a_pending_handover_survives_trimming_the_saved_chat() {
    let f = Fixture::new();
    let store = f.0.join("threads.json");
    let m = switching(&f).with_persistence(&store);
    let id = create(&m, &f, Provider::Codex).await;
    say(&m, &id, "first ask").await;
    for n in 0..205 {
        m.publish_event(&id, None, HarnessEventPayload::CommandOutputDelta { item_id: format!("cmd-{n}"), delta: "output".into() });
    }
    switch(&m, &id, Provider::Claude).await;
    m.shutdown().await;

    let m = f.manager().with_persistence(&store);
    assert!(!m.get_snapshot(&id).unwrap().items.iter().any(|i| i.text == "first ask"));
    say(&m, &id, "next").await;
    say(&m, &id, "again").await;
    let sent = told(&f, Provider::Claude);
    assert!(sent[0].contains("[User]\nfirst ask\n\n[Assistant]\ncodex: first ask"));
    assert_eq!(sent[1], "again");
    m.shutdown().await;
}

#[tokio::test]
async fn a_handover_survives_a_restart_and_a_deleted_session() {
    let f = Fixture::new();
    let store = f.0.join("threads.json");
    let m = switching(&f).with_persistence(&store);
    let id = create(&m, &f, Provider::Claude).await;
    say(&m, &id, "first ask").await;
    switch(&m, &id, Provider::Codex).await;
    say(&m, &id, "second ask").await;
    switch(&m, &id, Provider::Claude).await;
    m.flush_persistence().await.unwrap();
    m.shutdown().await;

    // Nothing was said since the switch, so Claude still has to be told what it missed.
    let m = switching(&f).with_persistence(&store);
    assert_eq!(m.get_snapshot(&id).unwrap().thread.native_resume_id.as_deref(), Some("cl-1"));
    say(&m, &id, "third ask").await;
    let sent = told(&f, Provider::Claude);
    let missed = sent.last().unwrap();
    assert!(missed.contains("codex: second ask") && !missed.contains("[User]\nfirst ask") && missed.ends_with("\n\nthird ask"), "{missed}");
    assert_eq!(launches(&f, "claude").last().unwrap(), r#"["--resume=cl-1"]"#);

    // A CLI that cannot start at all keeps its session for the next try.
    switch(&m, &id, Provider::Codex).await;
    say(&m, &id, "fourth ask").await;
    switch(&m, &id, Provider::Claude).await;
    fs::write(f.0.join("claude.broken"), []).unwrap();
    assert!(m.send_turn(&id, "fifth ask", None, "broken").await.is_err());
    assert_eq!(m.get_snapshot(&id).unwrap().thread.native_resume_id.as_deref(), Some("cl-1"));
    fs::remove_file(f.0.join("claude.broken")).unwrap();

    // One whose session is gone starts over with the whole chat.
    fs::write(f.0.join("claude.forgot"), []).unwrap();
    let snap = say(&m, &id, "fifth ask").await;
    let sent = told(&f, Provider::Claude);
    let all = sent.last().unwrap();
    assert!(["first ask", "codex: second ask", "codex: fourth ask"].iter().all(|said| all.contains(said)), "{all}");
    assert_eq!(snap.thread.native_resume_id.as_deref(), Some("cl-2"));
    assert!(snap.thread.cli_sessions.iter().all(|s| s.provider == Provider::Codex));

    m.shutdown().await;
    let m = switching(&f).with_persistence(&store);
    fs::write(f.0.join("codex.forgot"), []).unwrap();
    switch(&m, &id, Provider::Codex).await;
    let snap = say(&m, &id, "sixth ask").await;
    assert_eq!(snap.thread.native_resume_id.as_deref(), Some("cx-2"));
    assert!(told(&f, Provider::Codex).last().unwrap().contains("first ask"));
    m.shutdown().await;
}

#[tokio::test]
async fn steer_turn_with_attachments_resolves_images_and_codex_skills() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let f = Fixture::new();
    let codex_script = CODEX
        .replace(
            "prompt=params['input'][0]['text']",
            "prompt=[i for i in params['input'] if i['type']=='text'][0]['text']",
        )
        .replace(
            "    elif method == 'turn/steer':\n        assert params['expectedTurnId']==turn\n        if params['input'][0]['text']=='crash': os._exit(45)\n        delta(params['input'][0]['text'])\n        emit(dict(id=r['id'],result=dict(turnId=turn)))",
            "    elif method == 'turn/steer':\n        assert params['expectedTurnId']==turn\n        text=[i for i in params['input'] if i['type']=='text'][0]['text']\n        note('item/completed',turnId=turn,item=dict(id=turn+'-steer',type='userMessage',content=params['input']))\n        delta(text)\n        emit(dict(id=r['id'],result=dict(turnId=turn)))",
        );
    f.install("codex", &codex_script);
    f.install(
        "claude",
        &CLAUDE_NATIVE.replace(
            "text=r['message']['content'][0]['text']",
            "text=[b['text'] for b in r['message']['content'] if b['type']=='text'][-1]",
        ),
    );
    let m = f.manager();
    let png = Upload::new("steer.png", b"\x89PNG steer fixture");

    // Codex steer resolves both localImage and $deploy skill, and attaches metadata to echoed steer item.
    let cx = create(&m, &f, Provider::Codex).await;
    let cx_turn = m.send_turn(&cx, "hold", None, "cx-hold").await.unwrap().turn_id;
    assert_eq!(
        m.steer_turn_with_attachments(&cx, &cx_turn, "/status", &[png.attachment()], "cx-slash-att")
            .await
            .unwrap_err(),
        "slash_attachments_unsupported"
    );
    m.steer_turn_with_attachments(&cx, &cx_turn, "check $deploy, not $retired", &[png.attachment()], "cx-steer-att")
        .await
        .unwrap();
    let steer_rpc = logged(&f, "codex", |r| r["method"] == "turn/steer").await;
    assert_eq!(
        steer_rpc["params"]["input"],
        json!([
            {"type":"localImage","path":png.canonical()},
            {"type":"text","text":"check $deploy, not $retired"},
            {"type":"skill","name":"deploy","path":"/skills/deploy/SKILL.md"},
        ])
    );
    let cx_snap = until(&m, &cx, |s| s.items.iter().any(|i| i.id == format!("{cx_turn}-steer"))).await;
    let cx_user = cx_snap.items.iter().find(|i| i.id == format!("{cx_turn}-steer")).unwrap();
    assert_eq!(cx_user.metadata["attachments"][0]["name"], "steer.png");

    // Claude steer sends base64 image block and records attachment metadata on the steer user item.
    let cl = m.create_thread(Provider::Claude, f.cwd(), None, None, None, "create-cl").await.unwrap().thread_id;
    let cl_turn = m.send_turn(&cl, "hold", None, "cl-hold").await.unwrap().turn_id;
    m.steer_turn_with_attachments(&cl, &cl_turn, "also inspect this", &[png.attachment()], "cl-steer-att")
        .await
        .unwrap();
    let steered = logged(&f, "claude", |v| {
        v["type"] == "user" && v["message"]["content"].as_array().is_some_and(|a| a.len() == 2)
    })
    .await;
    assert_eq!(
        steered["message"]["content"],
        json!([
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":STANDARD.encode(b"\x89PNG steer fixture")}},
            {"type":"text","text":"also inspect this"},
        ])
    );
    let cl_snap = m.get_snapshot(&cl).unwrap();
    let cl_steered_item = cl_snap.items.iter().rfind(|i| i.role == ChatRole::User).unwrap();
    assert_eq!(cl_steered_item.text, "also inspect this");
    assert_eq!(cl_steered_item.metadata["attachments"][0]["name"], "steer.png");
    m.shutdown().await;
}

#[tokio::test]
async fn codex_second_interrupt_force_stops_stuck_turn_without_killing_shared_app_server() {
    let f = Fixture::new();
    let stuck_codex = CODEX_ECHO.replace(
        "    elif method == 'turn/interrupt':\n        emit(dict(id=r['id'],result={}))\n        note('turn/completed',turn=dict(id=turn,status='interrupted'))",
        "    elif method == 'turn/interrupt':\n        emit(dict(id=r['id'],result={}))",
    );
    fs::create_dir(f.0.join("rollouts")).unwrap();
    f.install("codex", &stuck_codex);
    let m = f.manager();

    let stuck_id = m.create_thread(Provider::Codex, f.cwd(), None, None, None, "cx-a").await.unwrap().thread_id;
    let sibling_id = m.create_thread(Provider::Codex, f.cwd(), None, None, None, "cx-b").await.unwrap().thread_id;

    let stuck_turn = m.send_turn(&stuck_id, "hold", None, "a-hold").await.unwrap().turn_id;
    let sibling_turn = m.send_turn(&sibling_id, "hold", None, "b-hold").await.unwrap().turn_id;

    // 1st interrupt puts stuck_id into Stopping.
    m.interrupt_turn(&stuck_id, Some(&stuck_turn), "stop-1").await.unwrap();
    assert_eq!(m.get_snapshot(&stuck_id).unwrap().thread.status, ThreadRunStatus::Stopping);

    // 2nd interrupt force-stops stuck_id immediately without killing the shared app-server.
    m.interrupt_turn(&stuck_id, Some(&stuck_turn), "stop-2").await.unwrap();
    let stuck_snap = m.get_snapshot(&stuck_id).unwrap();
    assert_eq!(stuck_snap.thread.status, ThreadRunStatus::Idle);
    assert_eq!(stuck_snap.thread.active_turn_id, None);

    // Sibling Codex thread on the same app-server remains active and healthy.
    let sibling_snap = m.get_snapshot(&sibling_id).unwrap();
    assert_eq!(sibling_snap.thread.active_turn_id.as_deref(), Some(sibling_turn.as_str()));
    assert_eq!(sibling_snap.thread.status, ThreadRunStatus::Running);
    m.shutdown().await;
}

#[tokio::test]
async fn slash_rename_plan_claude_model_effort_agy_fork_and_codex_settings_sync() {
    let f = Fixture::new();
    f.install(
        "claude",
        &CLAUDE_NATIVE.replace(
            "text=r['message']['content'][0]['text']",
            "text=[b['text'] for b in r['message']['content'] if b['type']=='text'][-1]",
        ),
    );
    f.install("codex", CODEX);
    f.install("agy", &AGY_LOOSE.replace("'agy-authoritative'", "f'agy-{os.getpid()}'"));
    let m = f.manager();

    let cl = create(&m, &f, Provider::Claude).await;
    let cx = m.create_thread(Provider::Codex, f.cwd(), None, None, None, "cx-open").await.unwrap().thread_id;
    let agy = m.create_thread(Provider::Antigravity, f.cwd(), None, None, None, "agy-open").await.unwrap().thread_id;

    // /rename across all 3 providers (+ /name alias on Claude + thread/name/set on Codex).
    for (tid, cmd, expected_title) in [
        (&cl, "/rename Auth Refactor", "Auth Refactor"),
        (&cl, "/name Claude Renamed", "Claude Renamed"),
        (&cx, "/rename Codex Sprint", "Codex Sprint"),
        (&agy, "/rename Agy Workspace", "Agy Workspace"),
    ] {
        let r = m.send_turn(tid, cmd, None, cmd).await.unwrap();
        assert!(r.turn_id.starts_with("local:"));
        assert_eq!(m.get_snapshot(tid).unwrap().thread.title, expected_title);
    }
    assert!(log(&f, "codex").iter().any(|r| {
        r["method"] == "thread/name/set" && r["params"]["name"] == "Codex Sprint"
    }));
    let empty_rename = m.send_turn(&cl, "/rename   ", None, "empty-rename").await.unwrap();
    assert!(empty_rename.turn_id.starts_with("local:"));
    assert!(m.get_snapshot(&cl).unwrap().items.last().unwrap().text.contains("Usage: `/rename <title>`"));

    // Claude /model <name> & /effort [level], while bare /model keeps its existing reply.
    m.send_turn(&cl, "/model", None, "bare-model").await.unwrap();
    assert!(m.get_snapshot(&cl).unwrap().items.last().unwrap().text.contains("Use the **Model** selector"));
    m.send_turn(&cl, "/model Opus 5.6", None, "set-model").await.unwrap();
    assert_eq!(m.get_snapshot(&cl).unwrap().thread.settings.model(), Some("claude-opus-5-6"));
    m.send_turn(&cl, "/model default", None, "reset-model").await.unwrap();
    assert_eq!(m.get_snapshot(&cl).unwrap().thread.settings.model(), None);

    m.send_turn(&cl, "/effort", None, "bare-effort").await.unwrap();
    assert!(m.get_snapshot(&cl).unwrap().items.last().unwrap().text.contains("Valid levels:"));
    m.send_turn(&cl, "/effort max", None, "set-effort").await.unwrap();
    if let ProviderSettings::Claude(cs) = m.get_snapshot(&cl).unwrap().thread.settings {
        assert_eq!(cs.effort.as_deref(), Some("max"));
    } else {
        panic!("expected Claude settings");
    }
    m.send_turn(&cl, "/effort reset", None, "reset-effort").await.unwrap();
    if let ProviderSettings::Claude(cs) = m.get_snapshot(&cl).unwrap().thread.settings {
        assert_eq!(cs.effort, None);
    }

    // /plan switches mode inline when bare, and strips /plan to run the prompt + attachments when non-empty.
    let plan_only = m.send_turn(&cl, "/plan", None, "cl-plan-only").await.unwrap();
    assert!(plan_only.turn_id.starts_with("local:"));
    if let ProviderSettings::Claude(cs) = m.get_snapshot(&cl).unwrap().thread.settings {
        assert_eq!(cs.permission_mode.as_deref(), Some("plan"));
    }
    m.update_settings(
        &cl,
        ProviderSettings::Claude(ClaudeSettings {
            permission_mode: Some("default".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    let png = Upload::new("plan.png", b"\x89PNG plan");
    let plan_turn = m
        .send_turn_with_attachments(&cl, "/plan sketch architecture", None, &[png.attachment()], "cl-plan-turn")
        .await
        .unwrap();
    assert!(!plan_turn.turn_id.starts_with("local:"));
    if let ProviderSettings::Claude(cs) = m.get_snapshot(&cl).unwrap().thread.settings {
        assert_eq!(cs.permission_mode.as_deref(), Some("plan"));
    }
    let cl_user = m.get_snapshot(&cl).unwrap().items.into_iter().rfind(|i| i.role == ChatRole::User).unwrap();
    assert_eq!(cl_user.text, "sketch architecture");
    assert_eq!(cl_user.metadata["attachments"][0]["name"], "plan.png");
    m.interrupt_turn(&cl, Some(&plan_turn.turn_id), "cl-plan-stop").await.unwrap();

    // Antigravity /fork and /side return "use_thread_command" inline, and fork falls back to ContinueFrom when stream-json.
    for cmd in ["/fork", "/side"] {
        assert_eq!(m.send_turn(&agy, cmd, None, cmd).await.unwrap_err(), "use_thread_command");
    }
    let agy_fork = m.run_thread_command(&agy, "fork", None).await.unwrap();
    assert_eq!(agy_fork.kind, "forked");
    let agy_child = agy_fork.thread.unwrap();
    assert_eq!(agy_child.provider, Provider::Antigravity);
    assert_eq!(agy_child.title, format!("[브랜치] {}", m.get_snapshot(&agy).unwrap().thread.title));

    // Codex /compact syncs pending settings via thread/resume only when settings changed after a turn.
    let cx_turn = m.send_turn(&cx, "hold", None, "cx-turn-1").await.unwrap().turn_id;
    m.interrupt_turn(&cx, Some(&cx_turn), "cx-stop-1").await.unwrap();
    until(&m, &cx, |s| s.thread.active_turn_id.is_none()).await;
    let resumes_before = log(&f, "codex").iter().filter(|r| r["method"] == "thread/resume").count();
    m.run_thread_command(&cx, "compact", None).await.unwrap();
    until(&m, &cx, |s| s.thread.active_turn_id.is_none()).await;
    assert_eq!(
        log(&f, "codex").iter().filter(|r| r["method"] == "thread/resume").count(),
        resumes_before,
        "zero extra thread/resume RPCs when settings have not changed"
    );
    m.update_settings(
        &cx,
        ProviderSettings::Codex(CodexSettings {
            model: Some("gpt-5.4".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    m.run_thread_command(&cx, "compact", None).await.unwrap();
    until(&m, &cx, |s| s.thread.active_turn_id.is_none()).await;
    assert_eq!(
        log(&f, "codex").iter().filter(|r| r["method"] == "thread/resume").count(),
        resumes_before + 1,
        "pending settings sync before compact"
    );
    m.shutdown().await;
}

#[tokio::test]
async fn restarting_nocap_checkpoints_a_running_codex_turn_before_closing_its_pipe() {
    let f = Fixture::new();
    f.install("codex", CODEX);
    let path = f.0.join("harness-threads.json");
    let m = f.manager().with_persistence(path.clone());
    let id = create(&m, &f, Provider::Codex).await;
    m.send_turn(&id, "hold", None, "first").await.unwrap();
    m.shutdown().await;
    // A late write after the pipe reported transport_closed must not replace the shutdown checkpoint.
    m.flush_persistence().await.unwrap();
    let next = f.manager().with_persistence(path);
    let restored = next.get_snapshot(&id).unwrap();
    assert_eq!(restored.thread.interrupted_reason.as_deref(), Some("interrupted_by_restart"));
    assert!(next.remote_only().take_restart_candidates().await.is_err());
    assert_eq!(next.take_restart_candidates().await.unwrap(), vec![(id.clone(), restored.epoch.clone())]);
    assert!(next.take_restart_candidates().await.unwrap().is_empty());
    next.resume_restart_turn(&id, restored.epoch, "hold").await.unwrap();
    assert!(next.get_snapshot(&id).unwrap().thread.active_turn_id.is_some());
    let calls = log(&f, "codex");
    assert_eq!(calls.iter().filter(|c| c["method"] == "thread/resume" && c["params"]["threadId"] == "thread-x").count(), 1);
    assert_eq!(calls.iter().filter(|c| c["method"] == "turn/start").count(), 2);
    next.shutdown().await;
}
