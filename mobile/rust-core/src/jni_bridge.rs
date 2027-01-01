// `guarded` needs unwinding: with `panic = "abort"`, any Rust panic would kill the host app process.
#[cfg(not(panic = "unwind"))]
compile_error!("JNI bridge requires panic=unwind for catch_unwind safety");

use std::{
    collections::HashMap,
    ffi::{CStr, c_void},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::{
        Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicI64, AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::{self, ThreadId},
};
use jni::{
    JNIEnv, JavaVM, NativeMethod,
    objects::{GlobalRef, JClass, JMethodID, JObject, JString},
    signature::{Primitive, ReturnType},
    sys::{JNI_ERR, JNI_VERSION_1_6, jboolean, jint, jlong, jmethodID, jstring, jvalue},
};
use crate::{client::MobileCoreEngine, mobile_core_version};

const NATIVE_CORE_CLASS: &CStr = c"com/nocap/mobile/core/NativeCore";
const STATE_CALLBACK_METHOD: &CStr = c"onStateChanged";
const STATE_CALLBACK_SIG: &CStr = c"(JJ)V";

static DISPATCH: OnceLock<SyncSender<()>> = OnceLock::new();
static HANDLES: LazyLock<Mutex<HashMap<i64, Arc<HandleSlot>>>> = LazyLock::new(Mutex::default);
static NEXT_ID: AtomicI64 = AtomicI64::new(1);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> { mutex.lock().unwrap_or_else(|e| e.into_inner()) }
fn guarded<T>(fallback: T, f: impl FnOnce() -> T) -> T { catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback) }
fn slot(id: jlong) -> Option<Arc<HandleSlot>> { lock(&HANDLES).get(&id).cloned() }
fn clear_exception(env: &mut JNIEnv) {
    if env.exception_check().unwrap_or(false) {
        drop(env.exception_clear());
    }
}
fn jstr(env: &mut JNIEnv, value: &JString) -> Option<String> {
    if value.is_null() {
        return None;
    }
    match env.get_string(value) {
        Ok(s) => Some(s.into()),
        Err(_) => {
            clear_exception(env);
            None
        }
    }
}
#[optimize(size)]
fn to_jstr(env: &JNIEnv, value: &str) -> jstring { env.new_string(value).map(JString::into_raw).unwrap_or(ptr::null_mut()) }

/// Formats a JNI `(class, method, signature)` triple without allocating intermediate `Cow<str>`s
/// via Rust 1.101.0 `CStr::display()`, stripping optional `L...;` object descriptor wrappers.
#[optimize(size)]
pub(crate) fn format_jni_symbol(class: &CStr, method: &CStr, sig: &CStr) -> String {
    let raw_class = format!("{}", class.display());
    let clean_class = raw_class
        .strip_prefix('L')
        .and_then(|s| s.strip_suffix(';'))
        .unwrap_or(&raw_class);
    format!("{clean_class}::{}{}", method.display(), sig.display())
}

// Per JNI spec, jmethodID stays valid across threads while the receiver's class is pinned by GlobalRef.
#[derive(Clone, Copy)]
struct CallbackMethod(jmethodID);
unsafe impl Send for CallbackMethod {}
unsafe impl Sync for CallbackMethod {}

#[derive(Default)]
struct Delivery { retired: bool, in_callback: Option<ThreadId>, delivered: u64 }

struct HandleSlot {
    engine: MobileCoreEngine,
    callback: GlobalRef,
    method: CallbackMethod,
    latest: Arc<AtomicU64>,
    delivery: Mutex<Delivery>,
    finished: Condvar,
}

impl HandleSlot {
    #[optimize(speed)]
    fn deliver(&self, env: &mut JNIEnv, id: i64) {
        let mut gate = lock(&self.delivery);
        let version = self.latest.load(Ordering::Acquire);
        if gate.retired || version <= gate.delivered { return; }
        gate.delivered = version;
        gate.in_callback = Some(thread::current().id());
        drop(gate);
        guarded((), || {
            let args = [jvalue { j: id }, jvalue { j: version as jlong }];
            drop(env.with_local_frame(8, |env| {
                // SAFETY: `self.method` was resolved on `self.callback`'s class with signature `(JJ)V`.
                unsafe {
                    env.call_method_unchecked(self.callback.as_obj(), JMethodID::from_raw(self.method.0), ReturnType::Primitive(Primitive::Void), &args)?;
                }
                Ok::<_, jni::errors::Error>(())
            }));
        });
        clear_exception(env);
        lock(&self.delivery).in_callback = None;
        self.finished.notify_all();
    }

    #[optimize(size)]
    fn retire(&self) {
        let mut gate = lock(&self.delivery);
        gate.retired = true;
        let me = thread::current().id();
        drop(self.finished.wait_while(gate, |g| g.in_callback.is_some_and(|w| w != me)).unwrap_or_else(|e| e.into_inner()));
        self.engine.shutdown();
    }
}

fn with_handle<T>(handle: jlong, fallback: T, call: impl FnOnce(Option<&MobileCoreEngine>) -> T) -> T {
    guarded(fallback, || { let s = slot(handle); call(s.as_ref().map(|s| &s.engine)) })
}

#[optimize(size)]
fn json_call(mut env: JNIEnv, fallback: &str, call: impl FnOnce(&mut JNIEnv) -> Option<String>) -> jstring {
    guarded(ptr::null_mut(), || {
        let resp = call(&mut env);
        clear_exception(&mut env);
        to_jstr(&env, resp.as_deref().unwrap_or(fallback))
    })
}

fn dispatch(vm: JavaVM, rx: Receiver<()>, ready: SyncSender<bool>) {
    let Ok(mut env) = vm.attach_current_thread_permanently() else { let _ = ready.send(false); return; };
    if ready.send(true).is_err() { return; }
    while rx.recv().is_ok() {
        // A single queued wake covers every handle, including concurrent producers.
        let pending: Vec<_> = lock(&HANDLES).iter().map(|(&id, s)| (id, s.clone())).collect();
        for (id, s) in pending { s.deliver(&mut env, id); }
    }
}

#[optimize(size)]
#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(vm: JavaVM, _reserved: *mut c_void) -> jint {
    guarded(JNI_ERR, || {
        let Ok(mut env) = vm.get_env() else { return JNI_ERR };
        macro_rules! m {
            ($n:literal, $s:literal, $f:ident) => { NativeMethod { name: $n.into(), sig: $s.into(), fn_ptr: $f as *mut c_void } };
        }
        let methods = [
            m!("nativeConnect", "(JLjava/lang/String;Ljava/lang/String;)V", Java_com_nocap_mobile_core_NativeCore_nativeConnect),
            m!("nativeDisconnect", "(J)V", Java_com_nocap_mobile_core_NativeCore_nativeDisconnect),
            m!("nativeNetworkChanged", "(J)V", Java_com_nocap_mobile_core_NativeCore_nativeNetworkChanged),
            m!("nativeProbeConnection", "(J)V", Java_com_nocap_mobile_core_NativeCore_nativeProbeConnection),
            m!("nativeSetPowerMode", "(JZ)V", Java_com_nocap_mobile_core_NativeCore_nativeSetPowerMode),
            m!("nativeSetNetworkAvailable", "(JZ)V", Java_com_nocap_mobile_core_NativeCore_nativeSetNetworkAvailable),
            m!("nativeDismissError", "(J)V", Java_com_nocap_mobile_core_NativeCore_nativeDismissError),
            m!("nativePair", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativePair),
            m!("nativeSendCommand", "(JLjava/lang/String;)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeSendCommand),
            m!("nativeSelectThread", "(JLjava/lang/String;)V", Java_com_nocap_mobile_core_NativeCore_nativeSelectThread),
            m!("nativeWatchSession", "(JLjava/lang/String;Ljava/lang/String;)V", Java_com_nocap_mobile_core_NativeCore_nativeWatchSession),
            m!("nativeDrainState", "(J)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeDrainState),
            m!("nativeLastBootstrapMs", "(J)J", Java_com_nocap_mobile_core_NativeCore_nativeLastBootstrapMs),
            m!("nativeRequestApprovalSync", "(J)J", Java_com_nocap_mobile_core_NativeCore_nativeRequestApprovalSync),
            m!("nativeDestroy", "(J)V", Java_com_nocap_mobile_core_NativeCore_nativeDestroy),
            m!("nativeVersion", "()Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeVersion),
            m!("nativeFetchBots", "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeFetchBots),
            m!("nativeFetchBotRuns", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;I)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeFetchBotRuns),
            m!("nativeDryRunBot", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeDryRunBot),
            m!("nativeTriggerBotRun", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeTriggerBotRun),
            m!("nativeCreateChatBot", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeCreateChatBot),
            m!("nativeToggleBot", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Z)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeToggleBot),
            m!("nativeRespondNeedsYou", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeRespondNeedsYou),
            m!("nativeUploadAttachment", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeUploadAttachment),
            m!("nativeDownloadAttachment", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;", Java_com_nocap_mobile_core_NativeCore_nativeDownloadAttachment),
        ];
        let Ok(class_name) = NATIVE_CORE_CLASS.to_str() else { return JNI_ERR };
        if env.register_native_methods(class_name, &methods).is_err() {
            clear_exception(&mut env);
            return JNI_ERR;
        }
        let ((tx, rx), (ready, attached)) = (sync_channel(1), sync_channel(1));
        if thread::Builder::new().name("nocap-jni-callback".into()).spawn(move || dispatch(vm, rx, ready)).is_err()
            || attached.recv() != Ok(true)
            || DISPATCH.set(tx).is_err()
        {
            return JNI_ERR;
        }
        JNI_VERSION_1_6
    })
}

#[optimize(size)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeCreate(mut env: JNIEnv, _c: JClass, callback: JObject) -> jlong {
    guarded(0, || {
        if callback.is_null() { return 0; }
        let Some(tx) = DISPATCH.get() else { return 0 };
        let (Ok(cb_name), Ok(cb_sig)) = (STATE_CALLBACK_METHOD.to_str(), STATE_CALLBACK_SIG.to_str()) else { return 0 };
        let Ok(class) = env.get_object_class(&callback) else { clear_exception(&mut env); return 0 };
        let Ok(mid) = env.get_method_id(class, cb_name, cb_sig) else { clear_exception(&mut env); return 0 };
        let Ok(callback) = env.new_global_ref(callback) else { clear_exception(&mut env); return 0 };
        let Ok(id) = NEXT_ID.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)) else { return 0 };
        let latest = Arc::new(AtomicU64::new(0));
        let pending = latest.clone();
        let Ok(engine) = MobileCoreEngine::new(Arc::new(move |version| {
            pending.fetch_max(version, Ordering::Release);
            let _ = tx.try_send(());
        })) else { return 0 };
        let _ = format_jni_symbol;
        lock(&HANDLES).insert(id, Arc::new(HandleSlot {
            engine, callback, method: CallbackMethod(mid.into_raw()), latest, delivery: Mutex::default(), finished: Condvar::new(),
        }));
        id
    })
}

macro_rules! jni_handle_void {
    ($($f:ident => $m:ident),* $(,)?) => { $(
        #[unsafe(no_mangle)]
        pub extern "system" fn $f(_env: JNIEnv, _c: JClass, handle: jlong) {
            with_handle(handle, (), |e| if let Some(e) = e { e.$m(); });
        }
    )* };
}
jni_handle_void!(
    Java_com_nocap_mobile_core_NativeCore_nativeDisconnect => disconnect,
    Java_com_nocap_mobile_core_NativeCore_nativeNetworkChanged => network_changed,
    Java_com_nocap_mobile_core_NativeCore_nativeProbeConnection => probe_connection,
    Java_com_nocap_mobile_core_NativeCore_nativeDismissError => dismiss_error,
);

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeSetPowerMode(_env: JNIEnv, _c: JClass, handle: jlong, background: jboolean) {
    with_handle(handle, (), |e| if let Some(e) = e { e.set_background(background != 0); });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeSetNetworkAvailable(_env: JNIEnv, _c: JClass, handle: jlong, available: jboolean) {
    with_handle(handle, (), |e| if let Some(e) = e { e.set_network_available(available != 0); });
}

macro_rules! jni_json_strs {
    ($($f:ident ($($a:ident),+) [$fb:literal] => $target:path),* $(,)?) => { $(
        #[optimize(size)]
        #[unsafe(no_mangle)]
        pub extern "system" fn $f(env: JNIEnv, _c: JClass, $($a: JString),+) -> jstring {
            json_call(env, $fb, |env| Some($target($(&jstr(env, &$a)?),+)))
        }
    )* };
}
jni_json_strs!(
    Java_com_nocap_mobile_core_NativeCore_nativeFetchSessionTranscript(ep, b, p, s) [r#"{"ok":false,"error":"invalid_command"}"#] => MobileCoreEngine::fetch_session_transcript,
    Java_com_nocap_mobile_core_NativeCore_nativeSearchSessions(ep, b, q, p, l, scope) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::search_remote_sessions,
    Java_com_nocap_mobile_core_NativeCore_nativeFetchQuotas(ep, b, l, r) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::fetch_remote_quotas,
    Java_com_nocap_mobile_core_NativeCore_nativeRefreshQuotas(ep, b, a, l, r) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::refresh_remote_quotas,
    Java_com_nocap_mobile_core_NativeCore_nativeStart5h(ep, b, a, w, l, r) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::start_remote_5h,
    Java_com_nocap_mobile_core_NativeCore_nativeActivateAccount(ep, b, p, a) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::activate_remote_account,
    Java_com_nocap_mobile_core_NativeCore_nativePair(ep, code, name) [r#"{"ok":false,"error":"Invalid pairing arguments"}"#] => MobileCoreEngine::pair_device,
    Java_com_nocap_mobile_core_NativeCore_nativeFetchBots(ep, b) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::fetch_remote_bots,
    Java_com_nocap_mobile_core_NativeCore_nativeDryRunBot(ep, b, id) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::dry_run_remote_bot,
    Java_com_nocap_mobile_core_NativeCore_nativeTriggerBotRun(ep, b, id) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::trigger_remote_bot_run,
    Java_com_nocap_mobile_core_NativeCore_nativeCreateChatBot(ep, b, id, draft) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::bots::create_chat_bot,
    Java_com_nocap_mobile_core_NativeCore_nativeRespondNeedsYou(ep, b, item, action, note) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::respond_remote_needs_you,
    Java_com_nocap_mobile_core_NativeCore_nativeUploadAttachment(ep, b, file_path, file_name, mime) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::upload_remote_attachment,
    Java_com_nocap_mobile_core_NativeCore_nativeDownloadAttachment(ep, b, attachment_id, dest_path) [r#"{"ok":false,"error":"invalid_command"}"#] => crate::download_remote_attachment,
);

#[optimize(size)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeFetchBotRuns(env: JNIEnv, _c: JClass, ep: JString, b: JString, bot_id: JString, limit: jint) -> jstring {
    json_call(env, r#"{"ok":false,"error":"invalid_command"}"#, |env| {
        Some(crate::fetch_remote_bot_runs(&jstr(env, &ep)?, &jstr(env, &b)?, &jstr(env, &bot_id)?, limit))
    })
}

#[optimize(size)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeToggleBot(env: JNIEnv, _c: JClass, ep: JString, b: JString, bot_id: JString, enabled: jboolean) -> jstring {
    json_call(env, r#"{"ok":false,"error":"invalid_command"}"#, |env| {
        Some(crate::toggle_remote_bot(&jstr(env, &ep)?, &jstr(env, &b)?, &jstr(env, &bot_id)?, enabled != 0))
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeConnect(mut env: JNIEnv, _c: JClass, handle: jlong, ep: JString, bearer: JString) {
    with_handle(handle, (), |e| if let (Some(e), Some(ep), Some(b)) = (e, jstr(&mut env, &ep), jstr(&mut env, &bearer)) { drop(e.connect(&ep, &b)); });
}

#[optimize(size)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeToggleRemoteNotifications(env: JNIEnv, _c: JClass, ep: JString, b: JString, enabled: jboolean) -> jstring {
    json_call(env, r#"{"ok":false,"error":"invalid_command"}"#, |env| Some(crate::toggle_remote_notifications(&jstr(env, &ep)?, &jstr(env, &b)?, enabled != 0)))
}

#[optimize(size)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativePairReplacing(env: JNIEnv, _c: JClass, ep: JString, code: JString, name: JString, replace_bearer: JString) -> jstring {
    json_call(env, r#"{"ok":false,"error":"Invalid pairing arguments"}"#, |env| {
        let (ep, code, name) = (jstr(env, &ep)?, jstr(env, &code)?, jstr(env, &name)?);
        let bearer = jstr(env, &replace_bearer);
        Some(MobileCoreEngine::pair_device_replacing(&ep, &code, &name, bearer.as_deref().map(str::trim).filter(|s| !s.is_empty())))
    })
}

#[optimize(speed)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeSendCommand(env: JNIEnv, _c: JClass, handle: jlong, cmd: JString) -> jstring {
    json_call(env, "device_offline", |env| {
        let result = slot(handle)?.engine.queue_command(&jstr(env, &cmd)?);
        Some(result.err().map_or("", |(code, _)| code).into())
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeSelectThread(mut env: JNIEnv, _c: JClass, handle: jlong, tid: JString) {
    with_handle(handle, (), |e| if let (Some(e), Some(id)) = (e, jstr(&mut env, &tid)) { e.select_thread(&id); });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeWatchSession(mut env: JNIEnv, _c: JClass, handle: jlong, provider: JString, sid: JString) {
    with_handle(handle, (), |e| if let (Some(e), Some(p), Some(s)) = (e, jstr(&mut env, &provider), jstr(&mut env, &sid)) { e.watch_session(&p, &s); });
}

#[optimize(speed)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeDrainState(env: JNIEnv, _c: JClass, handle: jlong) -> jstring {
    with_handle(handle, ptr::null_mut(), |e| match e { Some(e) => to_jstr(&env, &e.drain_snapshot_arc()), None => to_jstr(&env, "{}") })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeLastBootstrapMs(_env: JNIEnv, _c: JClass, handle: jlong) -> jlong {
    with_handle(handle, 0, |e| e.map_or(0, |e| e.last_bootstrap_ms() as jlong))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeRequestApprovalSync(_env: JNIEnv, _c: JClass, handle: jlong) -> jlong {
    with_handle(handle, 0, |e| e.map_or(0, |e| e.request_approval_sync() as jlong))
}

#[optimize(size)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeDestroy(_env: JNIEnv, _c: JClass, handle: jlong) {
    guarded((), || {
        let removed = lock(&HANDLES).remove(&handle);
        if let Some(s) = removed { s.retire(); }
    });
}

#[optimize(size)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeVersion(env: JNIEnv, _c: JClass) -> jstring {
    guarded(ptr::null_mut(), || to_jstr(&env, mobile_core_version()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cstr_display_formats_jni_descriptors_and_trims_object_wrappers() {
        assert_eq!(
            format_jni_symbol(NATIVE_CORE_CLASS, STATE_CALLBACK_METHOD, STATE_CALLBACK_SIG),
            "com/nocap/mobile/core/NativeCore::onStateChanged(JJ)V"
        );
        assert_eq!(
            format_jni_symbol(c"Lcom/nocap/mobile/core/StateCallback;", STATE_CALLBACK_METHOD, STATE_CALLBACK_SIG),
            "com/nocap/mobile/core/StateCallback::onStateChanged(JJ)V"
        );
    }
}
