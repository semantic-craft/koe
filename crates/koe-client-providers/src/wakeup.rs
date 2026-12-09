use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

type WakeupCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
enum SlotState {
    #[default]
    Empty,
    Armed(WakeupCallback),
    Closed,
}

/// Thread-safe, zero-`unsafe` callback slot shared by background producers to wake a host scheduler.
///
/// `notify()` holds the read lock while invoking the callback; `clear()` and `close()` acquire the
/// write lock so once either returns, no in-flight callback remains running.
#[derive(Clone, Default)]
pub struct WakeupSignal(Arc<RwLock<SlotState>>);

impl fmt::Debug for WakeupSignal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WakeupSignal").finish_non_exhaustive()
    }
}

impl WakeupSignal {
    /// Creates an unarmed wakeup signal.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs or replaces the wakeup callback, returning `false` if this signal was closed.
    pub fn set(&self, callback: Arc<dyn Fn() + Send + Sync>) -> bool {
        let mut slot = self.0.write().unwrap_or_else(PoisonError::into_inner);
        if matches!(*slot, SlotState::Closed) {
            return false;
        }
        *slot = SlotState::Armed(callback);
        true
    }

    /// Clears the installed callback and waits for any in-flight invocation to finish.
    /// Returns `false` if this signal was already permanently closed.
    pub fn clear(&self) -> bool {
        let mut slot = self.0.write().unwrap_or_else(PoisonError::into_inner);
        if matches!(*slot, SlotState::Closed) {
            return false;
        }
        *slot = SlotState::Empty;
        true
    }

    /// Permanently clears the callback, waits for any in-flight invocation, and rejects future `set()`.
    pub fn close(&self) {
        let mut slot = self.0.write().unwrap_or_else(PoisonError::into_inner);
        *slot = SlotState::Closed;
    }

    /// Invokes the installed callback if armed.
    pub fn notify(&self) {
        let slot = self.0.read().unwrap_or_else(PoisonError::into_inner);
        if let SlotState::Armed(callback) = &*slot {
            callback();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn clear_waits_for_inflight_notify_and_close_rejects_rearming() {
        let signal = WakeupSignal::new();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release = Arc::new(std::sync::Mutex::new(release_rx));
        let finished = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));

        let cb_finished = Arc::clone(&finished);
        let cb_calls = Arc::clone(&calls);
        let cb_release = Arc::clone(&release);
        let cb_entered = Arc::new(std::sync::Mutex::new(Some(entered_tx)));
        assert!(signal.set(Arc::new(move || {
            cb_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(tx) = cb_entered.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let _ = cb_release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2));
            cb_finished.store(true, Ordering::SeqCst);
        })));

        let notifier = {
            let signal = signal.clone();
            thread::spawn(move || signal.notify())
        };
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let (cleared_tx, cleared_rx) = mpsc::channel();
        let clearer = {
            let signal = signal.clone();
            thread::spawn(move || {
                let ok = signal.clear();
                let _ = cleared_tx.send(ok);
            })
        };

        assert!(cleared_rx.recv_timeout(Duration::from_millis(30)).is_err());
        release_tx.send(()).unwrap();
        assert!(cleared_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        assert!(finished.load(Ordering::SeqCst));
        notifier.join().unwrap();
        clearer.join().unwrap();

        signal.notify();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        signal.close();
        assert!(!signal.set(Arc::new(|| {})));
        assert!(!signal.clear());
    }
}
