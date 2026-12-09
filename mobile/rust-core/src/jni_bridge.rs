use std::{
    collections::HashMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::{
        Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::{self, ThreadId},
};

use jni::{
    JNIEnv, JavaVM, NativeMethod,
    objects::{GlobalRef, JClass, JObject, JString, JValue},
    sys::{JNI_ERR, JNI_VERSION_1_6, jboolean, jint, jlong, jstring},
};

use crate::{client::MobileCoreEngine, mobile_core_version};

type Wake = (i64, u64);
static DISPATCH: OnceLock<SyncSender<Wake>> = OnceLock::new();
static HANDLES: LazyLock<Mutex<HashMap<i64, Arc<HandleSlot>>>> = LazyLock::new(Mutex::default);
static NEXT_ID: Mutex<i64> = Mutex::new(1);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn guarded<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

#[derive(Default)]
struct Delivery {
    retired: bool,
    in_callback: Option<ThreadId>,
    delivered: u64,
}

struct HandleSlot {
    engine: MobileCoreEngine,
    callback: GlobalRef,
    latest: Arc<AtomicU64>,
    delivery: Mutex<Delivery>,
    finished: Condvar,
}

impl HandleSlot {
    fn deliver(&self, env: &mut JNIEnv, id: i64) {
        let mut gate = lock(&self.delivery);
        let version = self.latest.load(Ordering::Acquire);
        if gate.retired || version <= gate.delivered {
            return;
        }
        gate.delivered = version;
        gate.in_callback = Some(thread::current().id());
        drop(gate);
        // JNI calls may synchronously drain or destroy this handle. Hold no locks here.
        guarded((), || {
            let _ = env.with_local_frame(8, |env| {
                env.call_method(
                    self.callback.as_obj(),
                    "onStateChanged",
                    "(JJ)V",
                    &[JValue::Long(id), JValue::Long(version as jlong)],
                )?;
                Ok::<_, jni::errors::Error>(())
            });
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
        });
        lock(&self.delivery).in_callback = None;
        self.finished.notify_all();
    }

    fn retire(&self) {
        let mut gate = lock(&self.delivery);
        gate.retired = true;
        let me = thread::current().id();
        let gate = self
            .finished
            .wait_while(gate, |g| g.in_callback.is_some_and(|who| who != me))
            .unwrap_or_else(|e| e.into_inner());
        drop(gate);
        self.engine.shutdown();
    }
}

fn slot(id: jlong) -> Option<Arc<HandleSlot>> {
    lock(&HANDLES).get(&id).cloned()
}

fn with_handle<T>(
    handle: jlong,
    fallback: T,
    call: impl FnOnce(Option<&MobileCoreEngine>) -> T,
) -> T {
    guarded(fallback, || {
        let slot = slot(handle);
        call(slot.as_ref().map(|slot| &slot.engine))
    })
}

fn dispatch(vm: JavaVM, rx: Receiver<Wake>, ready: SyncSender<bool>) {
    let Ok(mut env) = vm.attach_current_thread_permanently() else {
        let _ = ready.send(false);
        return;
    };
    if ready.send(true).is_err() {
        return;
    }
    while let Ok((id, _version)) = rx.recv() {
        if let Some(slot) = slot(id) {
            slot.deliver(&mut env, id);
        }
        // A full wake channel coalesces changes across handles. Check every pending
        // version before sleeping so the final update to a quiet handle is delivered.
        let pending: Vec<_> = lock(&HANDLES)
            .iter()
            .map(|(&id, s)| (id, s.clone()))
            .collect();
        for (id, slot) in pending {
            slot.deliver(&mut env, id);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(vm: JavaVM, _reserved: *mut c_void) -> jint {
    guarded(JNI_ERR, || {
        let Ok(mut env) = vm.get_env() else {
            return JNI_ERR;
        };
        macro_rules! method {
            ($name:literal, $sig:literal, $func:ident) => {
                NativeMethod {
                    name: $name.into(),
                    sig: $sig.into(),
                    fn_ptr: $func as *mut c_void,
                }
            };
        }
        // nativeCreate uses the exported JNI name so the callback interface may be
        // declared as a Kotlin SAM or a concrete class, with the same (JJ)V method.
        let methods = [
            method!(
                "nativeConnect",
                "(JLjava/lang/String;Ljava/lang/String;)V",
                Java_com_nocap_mobile_core_NativeCore_nativeConnect
            ),
            method!(
                "nativeDisconnect",
                "(J)V",
                Java_com_nocap_mobile_core_NativeCore_nativeDisconnect
            ),
            method!(
                "nativePair",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                Java_com_nocap_mobile_core_NativeCore_nativePair
            ),
            method!(
                "nativeSendCommand",
                "(JLjava/lang/String;)Z",
                Java_com_nocap_mobile_core_NativeCore_nativeSendCommand
            ),
            method!(
                "nativeSelectThread",
                "(JLjava/lang/String;)V",
                Java_com_nocap_mobile_core_NativeCore_nativeSelectThread
            ),
            method!(
                "nativeDrainState",
                "(J)Ljava/lang/String;",
                Java_com_nocap_mobile_core_NativeCore_nativeDrainState
            ),
            method!(
                "nativeDestroy",
                "(J)V",
                Java_com_nocap_mobile_core_NativeCore_nativeDestroy
            ),
            method!(
                "nativeVersion",
                "()Ljava/lang/String;",
                Java_com_nocap_mobile_core_NativeCore_nativeVersion
            ),
        ];
        if env
            .register_native_methods("com/nocap/mobile/core/NativeCore", &methods)
            .is_err()
        {
            return JNI_ERR;
        }
        let (tx, rx) = sync_channel(1);
        let (ready, attached) = sync_channel(1);
        if thread::Builder::new()
            .name("nocap-jni-callback".into())
            .spawn(move || dispatch(vm, rx, ready))
            .is_err()
            || attached.recv() != Ok(true)
            || DISPATCH.set(tx).is_err()
        {
            return JNI_ERR;
        }
        JNI_VERSION_1_6
    })
}

fn string(env: &mut JNIEnv, value: &JString) -> Option<String> {
    env.get_string(value).ok().map(Into::into)
}

fn java_string(env: &JNIEnv, value: &str) -> jstring {
    env.new_string(value)
        .map(JString::into_raw)
        .unwrap_or(ptr::null_mut())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeCreate(
    mut env: JNIEnv,
    _class: JClass,
    callback: JObject,
) -> jlong {
    guarded(0, || {
        let Some(tx) = DISPATCH.get() else { return 0 };
        let Ok(class) = env.get_object_class(&callback) else {
            return 0;
        };
        if env.get_method_id(class, "onStateChanged", "(JJ)V").is_err() {
            return 0;
        }
        let Ok(callback) = env.new_global_ref(callback) else {
            return 0;
        };
        let id = {
            let mut next = lock(&NEXT_ID);
            let Some(successor) = next.checked_add(1) else {
                return 0;
            };
            std::mem::replace(&mut *next, successor)
        };
        let latest = Arc::new(AtomicU64::new(0));
        let pending = latest.clone();
        let Ok(engine) = MobileCoreEngine::new(Arc::new(move |version| {
            pending.fetch_max(version, Ordering::Release);
            let _ = tx.try_send((id, version));
        })) else {
            return 0;
        };
        lock(&HANDLES).insert(
            id,
            Arc::new(HandleSlot {
                engine,
                callback,
                latest,
                delivery: Mutex::default(),
                finished: Condvar::new(),
            }),
        );
        id
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeConnect(
    mut env: JNIEnv,
    _class: JClass,
    handle: jlong,
    endpoint: JString,
    bearer: JString,
) {
    with_handle(handle, (), |engine| {
        if let (Some(engine), Some(endpoint), Some(bearer)) = (
            engine,
            string(&mut env, &endpoint),
            string(&mut env, &bearer),
        ) {
            let _ = engine.connect(&endpoint, &bearer);
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeDisconnect(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    with_handle(handle, (), |engine| {
        if let Some(engine) = engine {
            engine.disconnect();
        }
    })
}

// These exports are bound by name on first call rather than through
// RegisterNatives, which fails the whole library load when the installed
// NativeCore class does not declare one of the registered methods.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeFetchSessionTranscript(
    env: JNIEnv,
    _class: JClass,
    endpoint: JString,
    bearer: JString,
    provider: JString,
    session_id: JString,
) -> jstring {
    json_call(env, |env| {
        Some(MobileCoreEngine::fetch_session_transcript(
            &string(env, &endpoint)?,
            &string(env, &bearer)?,
            &string(env, &provider)?,
            &string(env, &session_id)?,
        ))
    })
}

fn json_call(mut env: JNIEnv, call: impl FnOnce(&mut JNIEnv) -> Option<String>) -> jstring {
    guarded(ptr::null_mut(), || {
        let response = call(&mut env);
        java_string(
            &env,
            response
                .as_deref()
                .unwrap_or(r#"{"ok":false,"error":"invalid_command"}"#),
        )
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeFetchQuotas(
    env: JNIEnv,
    _class: JClass,
    endpoint: JString,
    bearer: JString,
    lang: JString,
    range: JString,
) -> jstring {
    json_call(env, |env| {
        Some(crate::fetch_remote_quotas(
            &string(env, &endpoint)?,
            &string(env, &bearer)?,
            &string(env, &lang)?,
            &string(env, &range)?,
        ))
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeRefreshQuotas(
    env: JNIEnv,
    _class: JClass,
    endpoint: JString,
    bearer: JString,
    account_id: JString,
    lang: JString,
    range: JString,
) -> jstring {
    json_call(env, |env| {
        Some(crate::refresh_remote_quotas(
            &string(env, &endpoint)?,
            &string(env, &bearer)?,
            &string(env, &account_id)?,
            &string(env, &lang)?,
            &string(env, &range)?,
        ))
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeStart5h(
    env: JNIEnv,
    _class: JClass,
    endpoint: JString,
    bearer: JString,
    account_id: JString,
    window_id: JString,
    lang: JString,
    range: JString,
) -> jstring {
    json_call(env, |env| {
        Some(crate::start_remote_5h(
            &string(env, &endpoint)?,
            &string(env, &bearer)?,
            &string(env, &account_id)?,
            &string(env, &window_id)?,
            &string(env, &lang)?,
            &string(env, &range)?,
        ))
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeActivateAccount(
    env: JNIEnv,
    _class: JClass,
    endpoint: JString,
    bearer: JString,
    provider: JString,
    account_id: JString,
) -> jstring {
    json_call(env, |env| {
        Some(crate::activate_remote_account(
            &string(env, &endpoint)?,
            &string(env, &bearer)?,
            &string(env, &provider)?,
            &string(env, &account_id)?,
        ))
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeToggleRemoteNotifications(
    env: JNIEnv,
    _class: JClass,
    endpoint: JString,
    bearer: JString,
    enabled: jboolean,
) -> jstring {
    json_call(env, |env| {
        Some(crate::toggle_remote_notifications(
            &string(env, &endpoint)?,
            &string(env, &bearer)?,
            enabled != 0,
        ))
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeNetworkChanged(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    with_handle(handle, (), |engine| {
        if let Some(engine) = engine {
            engine.network_changed();
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeDismissError(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    with_handle(handle, (), |engine| {
        if let Some(engine) = engine {
            engine.dismiss_error();
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativePair(
    mut env: JNIEnv,
    _class: JClass,
    endpoint: JString,
    invite_code: JString,
    device_name: JString,
) -> jstring {
    guarded(ptr::null_mut(), || {
        let response = match (
            string(&mut env, &endpoint),
            string(&mut env, &invite_code),
            string(&mut env, &device_name),
        ) {
            (Some(endpoint), Some(code), Some(name)) => {
                MobileCoreEngine::pair_device(&endpoint, &code, &name)
            }
            _ => r#"{"ok":false,"error":"Invalid pairing arguments"}"#.into(),
        };
        java_string(&env, &response)
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativePairReplacing(
    mut env: JNIEnv,
    _class: JClass,
    endpoint: JString,
    invite_code: JString,
    device_name: JString,
    replace_bearer: JString,
) -> jstring {
    guarded(ptr::null_mut(), || {
        let response = match (
            string(&mut env, &endpoint),
            string(&mut env, &invite_code),
            string(&mut env, &device_name),
        ) {
            (Some(endpoint), Some(code), Some(name)) => {
                let bearer = string(&mut env, &replace_bearer);
                MobileCoreEngine::pair_device_replacing(
                    &endpoint,
                    &code,
                    &name,
                    bearer.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                )
            }
            _ => r#"{"ok":false,"error":"Invalid pairing arguments"}"#.into(),
        };
        java_string(&env, &response)
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeSendCommand(
    mut env: JNIEnv,
    _class: JClass,
    handle: jlong,
    command_json: JString,
) -> jboolean {
    with_handle(handle, 0, |engine| {
        engine
            .zip(string(&mut env, &command_json))
            .is_some_and(|(engine, cmd)| engine.send_command_json(&cmd).is_ok())
            .into()
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeSelectThread(
    mut env: JNIEnv,
    _class: JClass,
    handle: jlong,
    thread_id: JString,
) {
    with_handle(handle, (), |engine| {
        if let (Some(engine), Some(id)) = (engine, string(&mut env, &thread_id)) {
            engine.select_thread(&id);
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeDrainState(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
) -> jstring {
    with_handle(handle, ptr::null_mut(), |engine| {
        let json = engine
            .map(MobileCoreEngine::drain_snapshot_json)
            .unwrap_or_else(|| "{}".into());
        java_string(&env, &json)
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeDestroy(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    guarded((), || {
        let retired = lock(&HANDLES).remove(&handle);
        if let Some(slot) = retired {
            slot.retire();
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nocap_mobile_core_NativeCore_nativeVersion(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    guarded(ptr::null_mut(), || java_string(&env, mobile_core_version()))
}
