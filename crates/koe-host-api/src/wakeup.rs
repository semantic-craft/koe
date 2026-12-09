use crate::guard::WakeupReentrancyGuard;
use crate::{guarded, now, session_wakeup, with_session};
use std::ffi::c_void;
use std::sync::Arc;

/// Asynchronous host wakeup callback invoked from background threads when queued work
/// becomes ready or a local bridge request mutates session state.
///
/// Implementations must be lightweight, thread-safe, and must not re-enter the host C ABI
/// synchronously on the callback thread. `context` must remain valid until cleared with
/// `None` or until `koe_host_session_destroy` returns.
pub type KoeWakeupCallback = unsafe extern "C" fn(*mut c_void);

#[derive(Clone, Copy)]
struct RawContext(*mut c_void);

impl RawContext {
    fn as_ptr(self) -> *mut c_void {
        self.0
    }
}

// SAFETY: `koe_host_session_set_wakeup_callback` requires the caller to guarantee that
// `context` is thread-safe and remains valid until cleared or session destruction.
#[allow(unsafe_code)]
unsafe impl Send for RawContext {}

// SAFETY: `koe_host_session_set_wakeup_callback` requires the caller to guarantee that
// concurrent invocations from background threads may safely observe `context`.
#[allow(unsafe_code)]
unsafe impl Sync for RawContext {}

/// Registers or clears the asynchronous wakeup callback for a host session.
///
/// Passing `None` clears the callback and waits for any in-flight invocation to finish.
/// Returns `false` if `handle` is invalid, the session is closing, or called re-entrantly.
///
/// # Safety
/// When `callback` is `Some`, `callback` and `context` must remain valid and safe to call
/// concurrently from any background thread until cleared with `None` or until
/// `koe_host_session_destroy(handle)` returns.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn koe_host_session_set_wakeup_callback(
    handle: u64,
    callback: Option<KoeWakeupCallback>,
    context: *mut c_void,
) -> bool {
    guarded(|| {
        let Some(wakeup) = session_wakeup(handle) else {
            return false;
        };
        match callback {
            Some(cb) => {
                let ctx = RawContext(context);
                wakeup.set(Arc::new(move || {
                    let Some(_guard) = WakeupReentrancyGuard::enter() else {
                        return;
                    };
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        // SAFETY: Caller guarantees `cb` and `ctx` remain valid and
                        // thread-safe while registered; `WakeupSignal::clear`/`close`
                        // waits for this read-locked invocation to finish before teardown.
                        #[allow(unsafe_code)]
                        unsafe {
                            cb(ctx.as_ptr());
                        }
                    }));
                }))
            }
            None => wakeup.clear(),
        }
    })
}

/// Returns milliseconds until the next active runtime timer deadline, `0` when queued async
/// work is ready to drain immediately, or `-1` when idle (or if `handle` is invalid / re-entrant).
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn koe_host_session_next_timer_delay_ms(handle: u64, now_epoch_sec: u64) -> i64 {
    guarded(|| {
        with_session(handle, |rt| {
            rt.next_timer_delay_ms(now(now_epoch_sec))
                .map(|ms| ms.min(i64::MAX as u64) as i64)
        })
        .flatten()
    })
    .unwrap_or(-1)
}
