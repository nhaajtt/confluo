//! Keeps the PC from going to sleep while something runs (a download, a hand over).
//!
//! Windows only; elsewhere nothing is asked of the system. One guard for each running job: the
//! first one asks Windows to stay awake, the last one to leave gives it back, so a PC with
//! nothing running sleeps as the person set it. The screen may still turn off; only the system
//! is kept awake. The request is made by one thread of our own that waits for the end, because
//! Windows ties it to the thread that made it.

use std::sync::{Condvar, Mutex};

struct State {
    holders: usize,
    /// Whether the thread that keeps the request is running.
    keeping: bool,
}

static STATE: Mutex<State> = Mutex::new(State { holders: 0, keeping: false });
static CHANGED: Condvar = Condvar::new();

/// What is held while it lives. Drop it when the job ends, however it ends.
#[must_use = "the PC may sleep again as soon as this is dropped"]
pub struct Awake(());

/// The state, also after a thread panicked with the lock held: the numbers in it are kept right
/// at every step, so a poisoned lock says nothing about them.
fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Asks for the PC to stay awake until the returned guard (and every other one) is dropped.
/// When the thread that keeps the request cannot be started, the job still runs and the PC sleeps
/// as it is set to: nothing here may take a download down.
pub fn keep() -> Awake {
    keep_with(|work| std::thread::Builder::new().name("confluo-awake".into()).spawn(work).map(|_| ()))
}

fn keep_with(spawn: impl FnOnce(fn()) -> std::io::Result<()>) -> Awake {
    let mut s = state();
    s.holders += 1;
    if !s.keeping {
        s.keeping = true;
        if spawn(hold).is_err() {
            s.keeping = false;
        }
    }
    Awake(())
}

impl Drop for Awake {
    fn drop(&mut self) {
        let mut s = state();
        s.holders -= 1;
        CHANGED.notify_all();
    }
}

/// How many jobs hold the PC awake now.
pub fn holders() -> usize {
    state().holders
}

fn hold() {
    let asked = ask(true);
    let mut s = state();
    while s.holders > 0 {
        s = CHANGED.wait(s).unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    if asked {
        ask(false);
    }
    s.keeping = false;
}

/// True when the system took the request (always false where nothing is asked).
#[cfg(windows)]
fn ask(on: bool) -> bool {
    use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
    let flags = if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS };
    // SAFETY: a plain call with flags; it changes only the state of this thread, which owns the request.
    unsafe { SetThreadExecutionState(flags) != 0 }
}

#[cfg(not(windows))]
fn ask(_on: bool) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests here count holders, so they take turns.
    static TURN: Mutex<()> = Mutex::new(());

    #[test]
    fn the_pc_is_held_while_jobs_run_and_given_back_when_none_does() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let a = keep();
        let b = keep();
        assert_eq!(holders(), 2);
        drop(a);
        assert_eq!(holders(), 1, "one job still runs");
        drop(b);
        assert_eq!(holders(), 0);
        // The thread that keeps the request ends and a later job starts a new one.
        let t = std::time::Instant::now();
        while state().keeping {
            assert!(t.elapsed() < std::time::Duration::from_secs(5), "the request is never given back");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let c = keep();
        assert_eq!(holders(), 1);
        drop(c);
    }

    /// The thread cannot be started: no panic, no poisoned lock, and the count stays right.
    #[test]
    fn a_thread_that_cannot_start_takes_nothing_down() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = holders();
        // Wait for any request from another test to be given back first, so `keeping` is false.
        let t = std::time::Instant::now();
        while state().keeping && t.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let guard = std::panic::catch_unwind(|| keep_with(|_| Err(std::io::Error::other("no thread"))));
        let a = guard.expect("keep panicked when the thread could not be started");
        assert_eq!(holders(), before + 1);
        assert!(!STATE.is_poisoned(), "the lock was left poisoned");
        drop(a);
        assert_eq!(holders(), before);
        // Later calls work as before.
        let b = keep();
        assert_eq!(holders(), before + 1);
        drop(b);
    }

    #[cfg(windows)]
    #[test]
    fn windows_takes_the_request() {
        assert!(ask(true), "Windows refused to keep the system awake");
        assert!(ask(false));
    }
}
