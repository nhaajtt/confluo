//! Hand over in the window: one file from this PC to another, or one taken from another.
//!
//! One job at a time. The window asks, this side runs it in the engine and says what is going on
//! through one view that is sent whole each time it changes. Nothing starts but a command the
//! person's click made; the browser link never reaches this module.

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use confluo_engine::hand::{self, Decision, EndReason, Progress, ReceiveOptions, SendConfig, State, Via};
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::{oneshot, watch};

#[derive(Serialize, Clone, Default, PartialEq)]
pub struct LaneView {
    network: String,
    bytes: u64,
    alive: bool,
}

/// Everything the window shows about the one job, in plain values.
#[derive(Serialize, Clone, Default, PartialEq)]
pub struct HandView {
    /// "send", "receive" or "" when nothing is going on.
    role: &'static str,
    /// "idle", "connecting", "waiting", "asking", "running", "done", "failed".
    phase: &'static str,
    name: String,
    size: u64,
    done: u64,
    /// The code to give the other person (sending).
    code: String,
    listening: Vec<String>,
    /// The names of the listening networks that Windows calls public (its firewall may keep the
    /// other PC out); the window says it in its own language.
    warnings: Vec<String>,
    /// The address that took the file (sending).
    from: Option<String>,
    seconds_left: u64,
    lanes: Vec<LaneView>,
    /// The offer to answer (receiving).
    check: String,
    /// What the name says the file is, as a word the window has words for (`picture`, `document`, ...).
    claims: Option<String>,
    /// What to tell the person about the file or its name (a hidden program ending, a program
    /// behind the name, a look that could not be made); the window puts it in its own language.
    notices: Vec<confluo_engine::mismatch::Notice>,
    free: Option<u64>,
    /// How it ended, in words fit for the person.
    message: String,
    /// Why a send ended, as a code the window has words for; empty when `message` says it.
    reason: &'static str,
    saved: bool,
}

#[derive(Serialize)]
pub struct NetView {
    label: String,
    ip: String,
    ticked: bool,
    /// Why it is not ticked, as a word the window has words for (`tunnel`, `virtual`,
    /// `public_address`, `public_network`).
    note: Option<&'static str>,
    /// Windows calls this network public.
    public: bool,
}

#[derive(Default)]
pub struct Hand {
    view: Mutex<HandView>,
    /// Ends the running job when sent to.
    stop: Mutex<Option<watch::Sender<bool>>>,
    /// The person's answer to an offer.
    answer: Mutex<Option<oneshot::Sender<Decision>>>,
    saved_path: Mutex<Option<PathBuf>>,
}

fn show(app: &AppHandle, hand: &Hand, change: impl FnOnce(&mut HandView)) {
    let mut v = hand.view.lock().unwrap();
    let before = v.clone();
    change(&mut v);
    if *v != before {
        let _ = app.emit("confluo://hand", v.clone());
    }
}

pub fn networks() -> Vec<NetView> {
    hand::networks()
        .into_iter()
        .map(|n| NetView {
            public: n.public_warning().is_some(),
            label: n.label,
            ip: n.ip.to_string(),
            ticked: n.ticked,
            note: n.reason,
        })
        .collect()
}

pub fn view(hand: &Hand) -> HandView {
    hand.view.lock().unwrap().clone()
}

/// Gives the finished or failed job back to nothing.
pub fn clear(app: &AppHandle, hand: &Hand) {
    if matches!(view(hand).phase, "done" | "failed") {
        hand.saved_path.lock().unwrap().take();
        show(app, hand, |v| *v = HandView::default());
    }
}

pub fn stop(hand: &Hand) {
    if let Some(s) = hand.stop.lock().unwrap().as_ref() {
        let _ = s.send(true);
    }
    // A person who stops while the offer waits for an answer says no.
    if let Some(a) = hand.answer.lock().unwrap().take() {
        let _ = a.send(Decision::Decline);
    }
}

pub fn answer(hand: &Hand, accept: bool) {
    if let Some(a) = hand.answer.lock().unwrap().take() {
        let _ = a.send(if accept { Decision::Accept } else { Decision::Decline });
    }
}

pub fn saved_path(hand: &Hand) -> Option<PathBuf> {
    hand.saved_path.lock().unwrap().clone()
}

fn busy(hand: &Hand) -> bool {
    !matches!(view(hand).phase, "" | "idle" | "done" | "failed")
}

fn ips(text: &[String]) -> Result<Vec<IpAddr>, String> {
    let mut out = Vec::new();
    for t in text {
        let ip: IpAddr = t.parse().map_err(|_| "that is not a network address".to_string())?;
        // Only what this PC really has: a name from the window never opens a port elsewhere. A debug
        // build (never the released program) may also use this PC itself, for looking at the window
        // without touching a network card.
        let own = cfg!(debug_assertions) && ip.is_loopback();
        if !own && !hand::networks().iter().any(|n| n.ip == ip) {
            return Err("that network is not on this PC".into());
        }
        out.push(ip);
    }
    if out.is_empty() {
        return Err("choose at least one network".into());
    }
    out.truncate(hand::MAX_ADDRS);
    Ok(out)
}

pub fn send(app: AppHandle, hand: Arc<Hand>, path: String, on: Vec<String>) -> Result<(), String> {
    if busy(&hand) {
        return Err("a hand over is going on already".into());
    }
    let on = ips(&on)?;
    let path = PathBuf::from(path);
    let (stop_tx, mut stop_rx) = watch::channel(false);
    *hand.stop.lock().unwrap() = Some(stop_tx);
    show(&app, &hand, |v| {
        *v = HandView { role: "send", phase: "connecting", ..HandView::default() };
    });
    tauri::async_runtime::spawn(async move {
        let mut offering = match hand::offer(&path, SendConfig::new(on)).await {
            Ok(o) => o,
            Err(e) => {
                show(&app, &hand, |v| {
                    *v = HandView {
                        role: "send",
                        phase: "failed",
                        reason: e.reason(),
                        message: e.to_string(),
                        ..HandView::default()
                    };
                });
                return;
            }
        };
        let known = hand::networks();
        let warnings: Vec<String> = offering
            .listening()
            .iter()
            .filter_map(|a| {
                known
                    .iter()
                    .find(|n| n.ip == a.ip())
                    .filter(|n| n.public_warning().is_some())
                    .map(|n| n.label.clone())
            })
            .collect();
        let (name, size) = (offering.offer().name.clone(), offering.offer().size);
        let (code, listening) =
            (offering.code().to_text(), offering.listening().iter().map(ToString::to_string).collect());
        show(&app, &hand, |v| {
            *v = HandView {
                role: "send",
                phase: "waiting",
                name,
                size,
                code,
                listening,
                warnings,
                ..HandView::default()
            };
        });
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _ = stop_rx.changed() => offering.stop(),
                _ = tick.tick() => {
                    let left = offering.time_left().as_secs();
                    show(&app, &hand, |v| if v.phase == "waiting" { v.seconds_left = left });
                }
                s = offering.changed() => {
                    match s {
                        State::Waiting => {}
                        State::Claimed { from } => show(&app, &hand, |v| {
                            v.phase = "running";
                            v.from = Some(from.to_string());
                        }),
                        State::Sending { sent, total } => show(&app, &hand, |v| {
                            v.phase = "running";
                            v.done = sent;
                            v.size = total;
                        }),
                        State::Ended(r) => {
                            let (phase, reason) = ended(r);
                            show(&app, &hand, |v| {
                                v.phase = phase;
                                v.reason = reason;
                                v.code.clear();
                            });
                            break;
                        }
                    }
                }
            }
        }
        hand.stop.lock().unwrap().take();
    });
    Ok(())
}

fn ended(r: EndReason) -> (&'static str, &'static str) {
    match r {
        EndReason::Done => ("done", "endDone"),
        EndReason::Declined => ("failed", "endDeclined"),
        EndReason::Stopped => ("failed", "endStopped"),
        EndReason::Expired => ("failed", "endExpired"),
        EndReason::Stalled => ("failed", "endStalled"),
        EndReason::FileChanged => ("failed", "endChanged"),
        EndReason::NotWhole => ("failed", "endNotWhole"),
        EndReason::NotPlaced => ("failed", "endNotPlaced"),
    }
}

pub fn receive(
    app: AppHandle,
    hand: Arc<Hand>,
    code: String,
    dir: PathBuf,
    on: Vec<String>,
) -> Result<(), String> {
    if busy(&hand) {
        return Err("a hand over is going on already".into());
    }
    let code = hand::Code::parse(&code).map_err(|e| format!("That code is not valid: {e}"))?;
    let via: Vec<Via> =
        if on.is_empty() { vec![Via::Default] } else { ips(&on)?.into_iter().map(Via::Source).collect() };
    let mut opts = ReceiveOptions::new(dir);
    opts.via = via;
    let (ptx, mut prx) = watch::channel(Progress::default());
    let (stop_tx, stop_rx) = watch::channel(false);
    opts.progress = Some(ptx);
    opts.cancel = Some(stop_rx);
    *hand.stop.lock().unwrap() = Some(stop_tx);
    show(&app, &hand, |v| {
        *v = HandView { role: "receive", phase: "connecting", ..HandView::default() };
    });
    let (app2, hand2) = (app.clone(), hand.clone());
    let watcher = tauri::async_runtime::spawn(async move {
        while prx.changed().await.is_ok() {
            let p = prx.borrow().clone();
            show(&app2, &hand2, |v| {
                if v.phase == "running" {
                    v.done = p.done;
                    v.size = p.total.max(v.size);
                    v.lanes = p
                        .lanes
                        .iter()
                        .map(|l| LaneView { network: l.network.clone(), bytes: l.bytes, alive: l.alive })
                        .collect();
                }
            });
        }
    });
    tauri::async_runtime::spawn(async move {
        let (app3, hand3) = (app.clone(), hand.clone());
        let result = hand::receive(&code, opts, move |asked| async move {
            let (tx, rx) = oneshot::channel();
            *hand3.answer.lock().unwrap() = Some(tx);
            show(&app3, &hand3, |v| {
                v.phase = "asking";
                v.name = asked.name;
                v.size = asked.size;
                v.free = asked.free;
                v.claims = asked.claim_code.map(str::to_string);
                v.notices = asked.notices;
                v.check = asked.check.into();
            });
            let d = rx.await.unwrap_or(Decision::Decline);
            if d == Decision::Accept {
                show(&app3, &hand3, |v| v.phase = "running");
            }
            d
        })
        .await;
        watcher.abort();
        hand.stop.lock().unwrap().take();
        hand.answer.lock().unwrap().take();
        match result {
            Ok(got) => {
                *hand.saved_path.lock().unwrap() = Some(got.path.clone());
                show(&app, &hand, |v| {
                    v.phase = "done";
                    v.done = got.size;
                    v.size = got.size;
                    v.saved = true;
                    v.reason = "recordHand";
                    v.message = got.record.clone();
                    v.notices = got.notices.clone();
                });
            }
            Err(e) => show(&app, &hand, |v| {
                v.phase = "failed";
                v.reason = e.reason();
                v.message = e.to_string();
            }),
        }
    });
    Ok(())
}
