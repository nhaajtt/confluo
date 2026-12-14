//! Counts what "Is it what it says?" says about a list of files (one path per line):
//! `kind_eval <list.txt> [ordinary|mislabelled]`. For ordinary files the number that matters is how
//! many are spoken about; for a made-up mislabelled set, how many are found. Files are only read.

use std::collections::BTreeMap;
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let list = std::fs::read_to_string(&args[1]).expect("list");
    let expect_flag = args.get(2).is_some_and(|m| m == "mislabelled");
    let started = std::time::Instant::now();
    let d = confluo_engine::kind::Detector::shared().expect("model");
    println!("model loaded in {:.0} ms", started.elapsed().as_secs_f64() * 1000.0);
    let (mut total, mut claimed, mut said, mut errors) = (0usize, 0usize, 0usize, 0usize);
    let mut kinds: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let t = std::time::Instant::now();
    for line in list.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let path = Path::new(line);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let ext = name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_ascii_lowercase());
        total += 1;
        let entry = kinds.entry(ext).or_default();
        entry.0 += 1;
        if confluo_engine::mismatch::claim_of(name).is_some() {
            claimed += 1;
        }
        match d.identify_file(path, confluo_engine::kind::Mode::High) {
            Ok(p) => {
                if let Some(c) = confluo_engine::mismatch::judge(name, &p) {
                    said += 1;
                    entry.1 += 1;
                    println!("SAID {line} -> {} (model {}, {:.3})", c.sentence(name), p.dl, c.score);
                } else if expect_flag {
                    println!("MISSED {line} -> {} {:.3}", p.output, p.score);
                }
            }
            Err(e) => {
                errors += 1;
                println!("ERROR {line}: {e}");
            }
        }
    }
    let secs = t.elapsed().as_secs_f64();
    println!(
        "files {total}, kinds (extensions) {}, with a claim {claimed}, spoken about {said}, unreadable {errors}",
        kinds.len()
    );
    println!("{:.1} ms per file on average", secs * 1000.0 / total.max(1) as f64);
    if expect_flag {
        println!("found {said} of {total}");
    } else {
        println!("false alarms {said} of {total}");
    }
    let by: Vec<String> = kinds.iter().map(|(k, (n, _))| format!("{k}:{n}")).collect();
    println!("kinds: {}", by.join(" "));
}
