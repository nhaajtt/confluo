//! Two real processes: `confluo send` and `confluo receive`, with pretend links between them.
//! Everything on 127.0.0.x. The timed runs are `#[ignore]`d; run them on a quiet PC with
//! `cargo test -p confluo-cli --release --test hand -- --ignored --nocapture`.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use confluo_engine::hand::Code;
use confluo_testsrv::link::Link;

/// A code that names 127.0.0.x is refused in a release build unless this is set (a debug build,
/// which `cargo test` makes, takes it anyway). The timed runs are release builds on one PC.
fn loopback_codes() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: done once, before this test starts a process or reads a code; the other tests of
        // this file only set the same value.
        unsafe { std::env::set_var("CONFLUO_HAND_LOOPBACK", "1") };
    });
}

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_confluo")
}

fn write_file(path: &Path, size: u64) {
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut chunk = vec![0u8; 1 << 20];
    let mut left = size;
    while left > 0 {
        for b in chunk.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x >> 24) as u8;
        }
        let n = left.min(chunk.len() as u64) as usize;
        f.write_all(&chunk[..n]).unwrap();
        left -= n as u64;
    }
    // The file is on the disk before the test goes on: a big source file that is still being written
    // back by the system would take the disk from the transfer that is measured.
    f.into_inner().unwrap().sync_all().unwrap();
}

fn same(a: &Path, b: &Path) -> bool {
    let (mut x, mut y) = (std::fs::File::open(a).unwrap(), std::fs::File::open(b).unwrap());
    let (mut p, mut q) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let n = std::io::Read::read(&mut x, &mut p).unwrap();
        if n == 0 {
            return std::io::Read::read(&mut y, &mut q).unwrap() == 0;
        }
        if std::io::Read::read_exact(&mut y, &mut q[..n]).is_err() || p[..n] != q[..n] {
            return false;
        }
    }
}

struct Sender {
    child: Child,
    code: Code,
}

impl Drop for Sender {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_sender(file: &Path, on: &[&str]) -> Sender {
    start_sender_with(file, on, None)
}

/// `timeline`: a file the sender writes the times of its steps to.
fn start_sender_with(file: &Path, on: &[&str], timeline: Option<&Path>) -> Sender {
    loopback_codes();
    let mut cmd = Command::new(exe());
    cmd.arg("send").arg(file);
    if let Some(t) = timeline {
        cmd.env("CONFLUO_HAND_TIMELINE", t);
    }
    for o in on {
        cmd.args(["--on", o]);
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut code = None;
    let mut line = String::new();
    while code.is_none() {
        line.clear();
        assert!(out.read_line(&mut line).unwrap() > 0, "sender ended before it showed a code");
        if let Some(c) = line.strip_prefix("Code: ") {
            code = Some(Code::parse(c.trim()).unwrap());
        }
    }
    // Keep reading so that the sender never blocks on a full pipe.
    std::thread::spawn(move || for _ in out.lines() {});
    Sender { child, code: code.unwrap() }
}

fn start_receiver(code: &Code, dir: &Path, from: &[&str]) -> Child {
    start_receiver_with(code, dir, from, None)
}

fn start_receiver_with(code: &Code, dir: &Path, from: &[&str], timeline: Option<&Path>) -> Child {
    loopback_codes();
    let mut cmd = Command::new(exe());
    if let Some(t) = timeline {
        cmd.env("CONFLUO_HAND_TIMELINE", t);
    }
    cmd.arg("receive").arg(code.to_text()).args(["-o"]).arg(dir).arg("--yes");
    for f in from {
        cmd.args(["--from", f]);
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap()
}

#[test]
fn two_processes_hand_over_a_file_byte_exact() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let file: PathBuf = src.path().join("holiday.bin");
    write_file(&file, 9 * 1024 * 1024 + 77);
    let mut s = start_sender(&file, &["127.0.0.1", "127.0.0.2"]);
    let mut r = start_receiver(&s.code, dst.path(), &["127.0.0.1"]);
    assert!(r.wait().unwrap().success());
    assert!(s.child.wait().unwrap().success(), "the sender ends with success only when every piece verified");
    assert!(same(&file, &dst.path().join("holiday.bin")));
    assert_eq!(std::fs::read_dir(dst.path()).unwrap().count(), 1);
}

#[test]
fn a_receive_without_a_code_asks_for_it_and_takes_it_from_the_keyboard() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let file = src.path().join("a.bin");
    write_file(&file, 3 << 20);
    let mut s = start_sender(&file, &["127.0.0.1"]);
    let mut r = Command::new(exe())
        .arg("receive")
        .arg("-o")
        .arg(dst.path())
        .args(["--yes", "--from", "127.0.0.1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The code is typed, not given on the command line: the list of processes never shows it.
    writeln!(r.stdin.take().unwrap(), "{}", s.code.to_text()).unwrap();
    let out = r.wait_with_output().unwrap();
    let asked = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{asked}");
    assert!(asked.contains("Code: "), "it did not ask for the code: {asked}");
    assert!(s.child.wait().unwrap().success());
    assert!(same(&file, &dst.path().join("a.bin")));
}

#[test]
fn a_code_typed_wrong_is_refused_with_its_reason() {
    let mut r = Command::new(exe())
        .arg("receive")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(r.stdin.take().unwrap(), "not a code").unwrap();
    let out = r.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not valid"));
}

#[test]
fn a_used_code_cannot_be_used_again_and_the_wrong_code_fails() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let file = src.path().join("a.bin");
    write_file(&file, 3 << 20);
    let mut s = start_sender(&file, &["127.0.0.1"]);
    // A code with one character changed is refused by its check before anything is sent.
    let t = s.code.to_text();
    let mut bad = t.clone().into_bytes();
    bad[0] = if bad[0] == b'2' { b'3' } else { b'2' };
    let out =
        Command::new(exe()).args(["receive", &String::from_utf8(bad).unwrap(), "--yes"]).output().unwrap();
    assert!(!out.status.success());
    let mut r = start_receiver(&s.code, dst.path(), &[]);
    assert!(r.wait().unwrap().success());
    assert!(s.child.wait().unwrap().success());
    let again = start_receiver(&s.code, dst.path(), &[]).wait().unwrap();
    assert!(!again.success(), "the offer is over, nobody answers");
}

fn epoch_us() -> i128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as i128
}

/// Prints the marks of both programs in milliseconds from the moment the receiver was started
/// (negative: before it), the one list in time order. R is the receiver, S the sender.
fn print_timeline(title: &str, t0: i128, receiver: &Path, sender: &Path) {
    let mut rows: Vec<(i128, String)> = Vec::new();
    for (tag, path) in [("R", receiver), ("S", sender)] {
        for line in std::fs::read_to_string(path).unwrap_or_default().lines() {
            if let Some((us, what)) = line.split_once(' ')
                && let Ok(us) = us.parse::<i128>()
            {
                rows.push((us - t0, format!("{tag} {what}")));
            }
        }
    }
    rows.sort();
    println!("timeline, {title} (ms from the start of the receiver):");
    for (us, what) in rows {
        println!("  {:9.1}  {what}", us as f64 / 1000.0);
    }
}

/// Sender on two addresses, a pretend link in front of each; returns seconds, or None if it failed.
fn linked_run(
    size: u64,
    rates: [Option<u64>; 2],
    cut_fast_at: Option<f64>,
    cut_both_at: Option<f64>,
) -> (Option<f64>, bool, f64) {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let file = src.path().join("big.bin");
    write_file(&file, size);
    let (tl_s, tl_r) = (src.path().join("sender.timeline"), dst.path().join("receiver.timeline"));
    let s = start_sender_with(&file, &["127.0.0.1", "127.0.0.2"], Some(&tl_s));
    let d = Duration::from_millis(10);
    let (a, b) = rt.block_on(async {
        (
            Link::start("127.0.0.11".parse().unwrap(), s.code.addrs()[0], rates[0], d).await,
            Link::start("127.0.0.12".parse().unwrap(), s.code.addrs()[1], rates[1], d).await,
        )
    });
    let code = s.code.with_addrs(vec![a.addr, b.addr]).unwrap();
    let started = Instant::now();
    let t0 = epoch_us();
    let mut r = start_receiver_with(&code, dst.path(), &["127.0.0.21"], Some(&tl_r));
    let mut cut_done = (false, false);
    let status = loop {
        if let Some(st) = r.try_wait().unwrap() {
            break st;
        }
        let t = started.elapsed().as_secs_f64();
        if !cut_done.0 && cut_fast_at.is_some_and(|c| t > c) {
            a.cut();
            cut_done.0 = true;
        }
        if !cut_done.1 && cut_both_at.is_some_and(|c| t > c) {
            a.cut();
            b.cut();
            cut_done.1 = true;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let secs = started.elapsed().as_secs_f64();
    std::thread::sleep(Duration::from_millis(200)); // the sender writes its last marks after the receiver is gone
    if cut_fast_at.is_none() && cut_both_at.is_none() {
        print_timeline(&format!("{} MiB over {:?}", size >> 20, rates), t0, &tl_r, &tl_s);
    }
    let exact = status.success() && same(&file, &dst.path().join("big.bin"));
    (status.success().then_some(secs), exact, secs)
}

#[test]
#[ignore = "timed: run alone on a quiet PC"]
fn numbers_shares_of_the_sum() {
    let mib = 1024.0 * 1024.0;
    let mut shares = Vec::new();
    let mut misses: Vec<String> = Vec::new();
    for run in 1..=5 {
        let (t, exact, _) = linked_run(64 << 20, [Some(4 << 20), Some(2 << 20)], None, None);
        let t = t.unwrap();
        println!(
            "run {run}: 64 MiB over 4+2 MiB/s in {t:.1} s = {:.2} MiB/s = {:.0} % of the sum, byte exact {exact}",
            64.0 / t,
            64.0 / t / 6.0 * 100.0
        );
        assert!(exact);
        shares.push(64.0 / t / 6.0);
        let _ = mib;
    }
    println!("shares of the sum, all five runs: {shares:.3?}");
    // Fast link cut at 6 s.
    let (t, exact, _) = linked_run(64 << 20, [Some(4 << 20), Some(2 << 20)], Some(6.0), None);
    let t = t.unwrap();
    // Done by the cut at the rate of both links; the rest at the slow link's.
    let rest = (64.0f64 - 6.0 * 6.0 * 0.9).max(0.0) / 2.0;
    println!(
        "cut at 6 s: done in {t:.1} s, byte exact {exact}; the slow link needs about {rest:.1} s for what is left, so {:.2} times",
        (t - 6.0) / rest
    );
    assert!(exact);
    if (t - 6.0) / rest > 1.3 {
        misses.push(format!(
            "cut: the rest took {:.2} times what the slow link needs, 1.3 is the most",
            (t - 6.0) / rest
        ));
    }
    // Both cut at 6 s: an error within 10 s.
    let (t, _, secs) = linked_run(64 << 20, [Some(4 << 20), Some(2 << 20)], None, Some(6.0));
    if t.is_some() {
        misses.push("both links were cut and it still finished".into());
    }
    if secs - 6.0 > 10.0 {
        misses.push(format!("both cut: the error came {:.1} s after the cut, 10 s is the most", secs - 6.0));
    }
    println!(
        "both cut at 6 s: {}",
        t.map_or("ended with an error".to_string(), |t| format!("finished in {t:.1} s (not cut)"))
    );
    // The aim: every run at least 85 % of the sum. Everything is printed above before it is judged.
    if !shares.iter().all(|s| *s >= 0.85) {
        misses.push(format!("shares of the sum {shares:.3?}, 85 % is the least"));
    }
    assert!(misses.is_empty(), "aims not reached: {misses:?}");
}

/// What this disk writes and flushes alone: the same number of bytes, in pieces of 1 MiB, one file,
/// `sync_all` at the end. A hand over cannot go faster than the disk it writes to.
fn disk_alone(dir: &Path, mib: u64) -> f64 {
    let path = dir.join("disk-alone.bin");
    let chunk = vec![0x5Au8; 1 << 20];
    let t = Instant::now();
    {
        let mut f = std::fs::File::create(&path).unwrap();
        for _ in 0..mib {
            f.write_all(&chunk).unwrap();
        }
        f.sync_all().unwrap();
    }
    let rate = mib as f64 / t.elapsed().as_secs_f64();
    std::fs::remove_file(&path).unwrap();
    rate
}

/// The aim: a hand over on loopback goes at least 80 % as fast as the disk it writes to can write and
/// flush the same bytes alone, measured in the same run (the disk of a PC varies from minute to
/// minute, so a fixed number says more about the disk than about the program). The disk is measured
/// just before and just after, and the faster of the two is the yardstick; both numbers and the
/// transfer's are printed before anything is judged.
#[test]
#[ignore = "timed: run alone on a quiet PC"]
fn numbers_unlimited_loopback() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let file = src.path().join("huge.bin");
    write_file(&file, 2048 << 20);
    let (tl_s, tl_r) = (src.path().join("sender.timeline"), dst.path().join("receiver.timeline"));
    let before = disk_alone(dst.path(), 2048);
    let s = start_sender_with(&file, &["127.0.0.1", "127.0.0.2"], Some(&tl_s));
    let started = Instant::now();
    let t0 = epoch_us();
    let mut r = start_receiver_with(&s.code, dst.path(), &["127.0.0.1"], Some(&tl_r));
    assert!(r.wait().unwrap().success());
    let secs = started.elapsed().as_secs_f64();
    std::thread::sleep(Duration::from_millis(200));
    let after = disk_alone(dst.path(), 2048);
    print_timeline("2 GiB on loopback", t0, &tl_r, &tl_s);
    let rate = 2048.0 / secs;
    let disk = before.max(after);
    println!(
        "2 GiB on loopback: {secs:.2} s = {rate:.0} MiB/s; the same disk writes and flushes 2 GiB alone at {before:.0} MiB/s before and {after:.0} MiB/s after: {:.0} % of the faster ({disk:.0} MiB/s)",
        rate / disk * 100.0
    );
    assert!(same(&file, &dst.path().join("huge.bin")));
    assert!(rate >= 0.8 * disk, "{rate:.0} MiB/s is under 80 % of the disk's {disk:.0} MiB/s");
}

/// Nothing starts a hand over but the person: the browser bridge has no way to the engine at all
/// (it does not depend on it), and the app's door for links offers only links.
#[test]
fn the_browser_bridge_cannot_start_a_hand_over() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let manifest = std::fs::read_to_string(root.join("confluo-bridge/Cargo.toml")).unwrap();
    assert!(!manifest.contains("confluo-engine"), "the bridge must not reach the engine");
    let src = std::fs::read_to_string(root.join("confluo-bridge/src/lib.rs")).unwrap();
    assert!(!src.contains("hand::") && !src.contains("confluo_engine"));
    // The only thing the bridge hands on is a link, and only a web link.
    assert!(src.contains("http") && src.contains("https"));
}
