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

/// Asks for the PC to stay awake until the returned guard (and every other one) is dropped.
pub fn keep() -> Awake {
    let mut s = STATE.lock().unwrap();
    s.holders += 1;
    if !s.keeping {
        s.keeping = true;
        std::thread::Builder::new().name("confluo-awake".into()).spawn(hold).expect("spawn awake thread");
    }
    Awake(())
}

impl Drop for Awake {
    fn drop(&mut self) {
        let mut s = STATE.lock().unwrap();
        s.holders -= 1;
        CHANGED.notify_all();
    }
}

/// How many jobs hold the PC awake now.
pub fn holders() -> usize {
    STATE.lock().unwrap().holders
}

fn hold() {
    let asked = ask(true);
    let mut s = STATE.lock().unwrap();
    while s.holders > 0 {
        s = CHANGED.wait(s).unwrap();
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

    #[test]
    fn the_pc_is_held_while_jobs_run_and_given_back_when_none_does() {
        let a = keep();
        let b = keep();
        assert_eq!(holders(), 2);
        drop(a);
        assert_eq!(holders(), 1, "one job still runs");
        drop(b);
        assert_eq!(holders(), 0);
        // The thread that keeps the request ends and a later job starts a new one.
        let t = std::time::Instant::now();
        while STATE.lock().unwrap().keeping {
            assert!(t.elapsed() < std::time::Duration::from_secs(5), "the request is never given back");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let c = keep();
        assert_eq!(holders(), 1);
        drop(c);
    }

    #[cfg(windows)]
    #[test]
    fn windows_takes_the_request() {
        assert!(ask(true), "Windows refused to keep the system awake");
        assert!(ask(false));
    }
}
