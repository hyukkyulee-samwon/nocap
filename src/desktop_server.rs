//! Lifecycle of the Mac app's detached execution server.
//! Only the process which acquired the HTTP listener can own this service.
//! A paired device cannot signal it through the remote or local HTTP API.
use super::{AppState, has_active_work};
use std::{
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    signal::unix::{Signal, SignalKind, signal},
};

static MANAGED: AtomicBool = AtomicBool::new(false);

pub(super) fn managed() -> bool {
    MANAGED.load(Ordering::Acquire)
}

pub(super) struct Control {
    stop: Signal,
    handoff: Signal,
}

pub(super) fn install() -> Option<Control> {
    if std::env::var("NOCAP_DESKTOP_SERVER").as_deref() != Ok("1") {
        return None;
    }
    let stop = signal(SignalKind::user_defined1()).expect("install desktop server control");
    let handoff = signal(SignalKind::user_defined2()).expect("install desktop handoff control");
    MANAGED.store(true, Ordering::Release);
    Some(Control { stop, handoff })
}

fn can_stop(busy: bool, updating: bool) -> bool {
    !busy && !updating
}

// The redemption worker can own the lock during a tick. Only a known idle
// state should release the previous sleep assertion.
fn redemption_needs_awake<T>(state: &tokio::sync::Mutex<T>, asserted: bool, check: impl FnOnce(&T) -> bool) -> bool {
    match state.try_lock() {
        Ok(attempts) => check(&attempts),
        Err(_) => asserted,
    }
}

// The GUI also holds an assertion while open. The server must keep the same
// features awake if the GUI exits. -w releases the assertion even on a crash.
fn ensure_awake(child: &mut Option<Child>, awake: bool) {
    if !awake {
        *child = None; // kill_on_drop
    } else if !child
        .as_mut()
        .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    {
        *child = Command::new("/usr/bin/caffeinate")
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env_clear()
            .kill_on_drop(true)
            .spawn()
            .ok();
    }
}

/// True only for an explicit quit, which must also stop the tunnel sidecar.
/// Bundle handoffs keep the sidecar so mobile clients can reconnect.
pub(super) async fn wait_for_stop(control: Option<Control>, state: &AppState) -> bool {
    let Some(mut control) = control else {
        return std::future::pending().await;
    };
    let mut assertion = None;
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let explicit_quit = tokio::select! {
            Some(()) = control.stop.recv() => true,
            Some(()) = control.handoff.recv() => false,
            _ = tick.tick() => {
                let busy = state.remote.is_enabled() || state.harness.active_turn_count() > 0
                    || state.bots.has_active_work();
                let awake = busy || redemption_needs_awake(&state.auto_redeem_state, assertion.is_some(), |attempts| {
                    super::should_keep_awake_for_banked_redeem(&state.store.read_arc(), attempts, chrono::Utc::now())
                });
                ensure_awake(&mut assertion, awake);
                continue;
            }
        };
        // Another client might have started work after the Mac's health check.
        let updating = state.updater.status().await.updating;
        if can_stop(has_active_work(state), updating) {
            return explicit_quit;
        }
        tracing::info!("Keeping busy desktop server running");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redemption_lock_contention_preserves_the_current_sleep_assertion() {
        let state = tokio::sync::Mutex::new(true);
        let tick = |asserted| redemption_needs_awake(&state, asserted, |pending| *pending);
        assert!(tick(false));
        let mut guard = state.try_lock().unwrap();
        *guard = false;
        assert!(tick(true));
        assert!(!tick(false));
        drop(guard);
        assert!(!tick(true));
    }

    #[test]
    fn requests_can_only_stop_an_idle_server_outside_an_update() {
        assert!(can_stop(false, false));
        assert!(!can_stop(true, false));
        assert!(!can_stop(false, true));
        assert!(!can_stop(true, true));
    }
}
