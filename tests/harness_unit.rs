#[path = "../src/harness/mod.rs"]
mod harness;

use chat_protocol::*;
use harness::{HarnessManager, ReplayResult};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    time::Duration,
};
use tokio::time::timeout;
use uuid::Uuid;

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
        )
    }
    fn cwd(&self) -> Option<String> {
        Some(self.0.display().to_string())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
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
        assert params['threadId']=='defaults'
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
    elif method is None:
        result=r['result']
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
for f,v in [('--input-format','stream-json'),('--output-format','stream-json'),('--permission-prompt-tool','stdio')]:
    assert args[args.index(f)+1]==v
assert '-p' in args and '--verbose' in args and '--include-partial-messages' in args
assert Path.cwd()==root
assert os.environ['LANG'] == os.environ['LC_ALL'] == 'en_US.UTF-8'
assert str(Path.home()/'.npm-global/bin') in os.environ['PATH'].split(':')
if args[args.index('--effort')+1]=='high':
    assert args[args.index('--resume')+1]=='session-authoritative'
    assert args[args.index('--model')+1]=='fable'
else:
    for flag,val in [('--model','opus'),('--effort','low'),('--permission-mode','plan'),('--allowedTools','Read'),('--resume','resume')]:
        assert args[args.index(flag)+1]==val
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
assert sys.argv[1:]==['--input-format','stream-json','--output-format','stream-json','--model','fixture','--conversation','resume']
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
            .env("NOCAP_FINDER_FIXTURE", "1")
            .env("PATH", "/usr/bin:/bin")
            .status()
            .unwrap();
        assert!(result.success());
        return;
    }
    let m = HarnessManager::new();
    assert!(m.probe_capabilities().await.iter().all(|c| c.available));
    let remote = m.remote_only();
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
    assert!(err.contains("not an existing directory"));
    let t = remote
        .create_thread(
            Provider::Codex,
            Some("~/.bun".into()),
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
        dirs::home_dir().unwrap().join(".bun")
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
    let remote = m.remote_only();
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
        json!({"cwd":f.cwd(),"threadId":id,"sandboxPolicy":{"type":"workspaceWrite"},"approvalsReviewer":"user","model":"m","effort":"high","serviceTier":"fast","approvalPolicy":"on-request","input":[{"type":"text","text":"hello"}]})
    );
    m.update_settings(id, ProviderSettings::default_for(Provider::Codex))
        .await
        .unwrap();
    m.send_turn(id, "hold", None, "auto").await.unwrap();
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
    assert_eq!(caps[1].slash_commands, ["help"]);
    assert_eq!(caps[1].models.len(), 5);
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
    assert!(frames.iter().all(|r| r["response"]["request_id"] != "s3"));
    m.shutdown().await;
}

#[tokio::test]
async fn agy_official_pipe_and_missing_cli() {
    let f = Fixture::new();
    let m = f.manager();
    let caps = m.probe_capabilities().await;
    assert!(!caps[2].available);
    assert_eq!(caps[2].surface, HarnessSurface::NativeFocusOnly);
    assert_eq!(caps[2].unavailable_reason.as_deref(), Some("cli_missing"));
    assert_eq!(
        caps[2].install_hint.as_deref(),
        Some("Install Antigravity CLI (`agy`) or use Focus Antigravity App.")
    );
    f.install("agy", AGY);
    assert_eq!(m.probe_capabilities().await, caps);
    assert!(m.probe_capabilities_fresh().await[2].available);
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
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text, "안녕하세요!");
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
#[tokio::test]
async fn websocket_cursor_permissions_and_revocation() {
    use axum::{Router, extract::WebSocketUpgrade, routing::get};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{WebSocketStream, tungstenite::Message};
    type Client = WebSocketStream<tokio::io::DuplexStream>;
    async fn send(ws: &mut Client, v: Value) {
        ws.send(Message::Text(v.to_string().into())).await.unwrap();
    }
    async fn recv(ws: &mut Client) -> Value {
        let msg = timeout(Duration::from_secs(4), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(msg.to_text().unwrap()).unwrap()
    }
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
    let manager = m.clone();
    let (revoke, _) = tokio::sync::broadcast::channel(4);
    let tx = revoke.clone();
    let route = get(move |upgrade: WebSocketUpgrade| {
        let m = manager.clone();
        let rx = tx.subscribe();
        async move {
            upgrade.on_upgrade(move |ws| {
                harness::ws::handle_harness_ws(
                    ws,
                    m,
                    vec![],
                    false,
                    false,
                    Some(rx),
                    Some("device".into()),
                )
            })
        }
    });
    let (c, s) = tokio::io::duplex(8192);
    let server = tokio::spawn(async move {
        axum::serve(MemoryListener(Some(s)), Router::new().route("/", route))
            .await
            .unwrap();
    });
    let (mut ws, _) = tokio_tungstenite::client_async("ws://fixture/", c)
        .await
        .unwrap();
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
    send(&mut ws,json!({"op":"subscribe","targets":[{"thread_id":id,"epoch":hello["epoch"],"after_seq":snap["snapshot"]["seq"]}]})).await;
    assert_eq!(recv(&mut ws).await["event"]["payload"]["diff"], "live");
    m.set_remote_shared(&id, false).unwrap();
    m.publish_event(
        &id,
        None,
        HarnessEventPayload::DiffUpdated {
            diff: "private".into(),
        },
    );
    send(
        &mut ws,
        json!({"op":"subscribe","targets":[{"thread_id":id,"after_seq":0}]}),
    )
    .await;
    assert_eq!(recv(&mut ws).await["code"], "thread_not_found");
    revoke.send("another".into()).unwrap();
    send(&mut ws, json!({"op":"ping","ts":42})).await;
    assert_eq!(recv(&mut ws).await, json!({"op":"pong","ts":42}));
    revoke.send("device".into()).unwrap();
    assert!(matches!(
        timeout(Duration::from_secs(1), ws.next()).await.unwrap(),
        None | Some(Ok(Message::Close(_)))
    ));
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
