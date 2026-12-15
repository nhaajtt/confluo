//! `confluo send <file>` and `confluo receive <code>`: hand one file to another PC.

use std::io::{BufRead, Write};
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use confluo_engine::hand::{self, Code, Decision, EndReason, ReceiveOptions, SendConfig, State, Via};

fn size_words(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let (mut v, mut u) = (bytes as f64, 0);
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{v:.0} B") } else { format!("{v:.1} {}", UNITS[u]) }
}

pub fn send(args: Vec<String>) -> ExitCode {
    hand::mark_time("sender started");
    let (mut file, mut on, mut life) = (None, Vec::<IpAddr>::new(), None);
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--on" => match it.next().and_then(|v| v.parse().ok()) {
                Some(ip) => on.push(ip),
                None => return fail("--on needs a network address, like 192.168.1.20"),
            },
            "--life" => match it.next().and_then(|v| v.parse::<u64>().ok()) {
                Some(s) if s > 0 => life = Some(Duration::from_secs(s.min(900))),
                _ => return fail("--life needs a number of seconds, at most 900"),
            },
            s if s.starts_with('-') => return fail("unknown option"),
            _ => file = Some(PathBuf::from(a)),
        }
    }
    let Some(file) = file else { return fail("no file given") };
    if on.is_empty() {
        on = hand::networks().into_iter().filter(|n| n.ticked).map(|n| n.ip).collect();
        on.truncate(hand::MAX_ADDRS);
        if on.is_empty() {
            return fail("no private network found; name one with --on <address>");
        }
    }
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
    rt.block_on(async move {
        if on.iter().any(|ip| !ip.is_loopback()) {
            println!(
                "Windows may ask whether to allow Confluo on your network the first time. Allow it for private networks only; \
                 the rule it makes stays until you remove it in Windows Security > Firewall."
            );
        }
        let mut cfg = SendConfig::new(on);
        if let Some(l) = life {
            cfg.life = l;
        }
        let mut offering = match hand::offer(&file, cfg).await {
            Ok(o) => o,
            Err(e) => return fail(&e.to_string()),
        };
        println!("File: {} ({})", offering.offer().name.replace(char::is_control, "?"), size_words(offering.offer().size));
        println!("Code: {}", offering.code().to_text());
        let known = hand::networks();
        for a in offering.listening() {
            println!("Listening on: {a}");
            if let Some(w) = known.iter().find(|n| n.ip == a.ip()).and_then(hand::Network::public_warning) {
                println!("{w}");
            }
        }
        println!("Whoever has this code can take this file once, so send it only to the person it is for.");
        let _ = std::io::stdout().flush();
        let mut last_state = State::Waiting;
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => offering.stop(),
                s = offering.changed() => {
                    if s != last_state {
                        match &s {
                            State::Claimed { from } => println!("Taken by {from}"),
                            State::Ended(r) => {
                                hand::mark_time("exit");
                                println!("{}", ended_words(*r));
                                return if *r == EndReason::Done { ExitCode::SUCCESS } else { ExitCode::FAILURE };
                            }
                            _ => {}
                        }
                        last_state = s;
                        let _ = std::io::stdout().flush();
                    }
                }
            }
        }
    })
}

pub fn receive(args: Vec<String>) -> ExitCode {
    hand::mark_time("receiver started");
    let (mut words, mut dir, mut yes, mut via) = (Vec::new(), PathBuf::from("."), false, Vec::new());
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" | "--dir" => match it.next() {
                Some(d) => dir = PathBuf::from(d),
                None => return fail("-o needs a folder"),
            },
            "--yes" => yes = true,
            "--from" => match it.next().and_then(|v| v.parse().ok()) {
                Some(ip) => via.push(Via::Source(ip)),
                None => return fail("--from needs a local address"),
            },
            "-i" | "--interface" => {
                let Some(want) = it.next() else { return fail("-i needs a network name") };
                let found = confluo_net::usable_interfaces().ok().and_then(|l| {
                    l.into_iter()
                        .find(|i| i.name.eq_ignore_ascii_case(&want) || i.label.eq_ignore_ascii_case(&want))
                });
                match found {
                    Some(i) => via.push(Via::Interface(i.bind_spec())),
                    None => return fail("no such network (see confluo interfaces)"),
                }
            }
            s if s.starts_with('-') && s.len() > 1 => return fail("unknown option"),
            _ => words.push(a),
        }
    }
    if words.is_empty() {
        // Without a code on the command line it is asked for, so that it does not stay in the
        // history of the terminal or the list of processes. Scripts give it as an argument.
        eprint!("Code: ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        if std::io::stdin().lock().read_line(&mut line).is_err() {
            return fail("no code given");
        }
        words.push(line);
    }
    let code = match Code::parse(&words.join(" ")) {
        Ok(c) => c,
        Err(e) => return fail(&format!("that code is not valid: {e}")),
    };
    hand::mark_time("code read");
    let mut opts = ReceiveOptions::new(dir);
    if !via.is_empty() {
        opts.via = via;
    }
    let (tx, rx) = tokio::sync::watch::channel(hand::Progress::default());
    opts.progress = Some(tx);
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
    rt.block_on(async move {
        let show = tokio::spawn(async move {
            let mut rx = rx;
            let mut last = 0u64;
            while rx.changed().await.is_ok() {
                let p = rx.borrow().clone();
                if p.total > 0 && p.done != last && (p.done - last > p.total / 20 || p.done == p.total) {
                    last = p.done;
                    let lanes: Vec<String> =
                        p.lanes.iter().map(|l| format!("{} {}", l.network, size_words(l.bytes))).collect();
                    println!(
                        "{:3}%  {} of {}  [{}]",
                        p.done * 100 / p.total,
                        size_words(p.done),
                        size_words(p.total),
                        lanes.join(" | ")
                    );
                }
            }
        });
        let result = hand::receive(&code, opts, move |asked| async move {
            println!("Offered: {} ({})", asked.name, size_words(asked.size));
            if let Some(c) = asked.claims {
                println!("The name says it is {c}.");
            }
            for n in &asked.notices {
                println!("Warning: {}", n.sentence);
            }
            println!("{}", asked.check);
            if yes {
                return Decision::Accept;
            }
            print!("Take this file? [y/N] ");
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            let _ = std::io::stdin().lock().read_line(&mut line);
            if line.trim().eq_ignore_ascii_case("y") { Decision::Accept } else { Decision::Decline }
        })
        .await;
        show.abort();
        hand::mark_time("exit");
        match result {
            Ok(got) => {
                println!("Saved: {}", got.path.display());
                println!("{}", got.record);
                for n in &got.notices {
                    println!("Warning: {}", n.sentence);
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(&e.to_string()),
        }
    })
}

fn ended_words(r: EndReason) -> &'static str {
    match r {
        EndReason::Done => "Done: the other PC has the whole file.",
        EndReason::Declined => "The other PC declined the file.",
        EndReason::Stopped => "Stopped.",
        EndReason::Expired => "The code ran out of time before anyone took the file.",
        EndReason::Stalled => "The other PC stopped answering, so the offer ended.",
        EndReason::FileChanged => "The file changed on this PC while it was sent, so the offer ended.",
        EndReason::NotWhole => "The other PC says what it got is not the whole file, so the offer ended.",
        EndReason::NotPlaced => {
            "The other PC has the whole file but did not say it put it in its place: look in its folder."
        }
    }
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("confluo: {msg}");
    ExitCode::from(2)
}
