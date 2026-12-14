//! Does remembering what worked per server beat the present tuner? A sweep over made-up servers
//! (each with its own link, per-connection cap, connection limit, ramp-up and noise), each visited
//! several times in a row, in virtual time with the real `Tuner`.
//!   tuner_sweep <first seed> <how many servers> [visits per server]
//! Prints, per policy, the mean time per visit and how often and how badly it lost against the
//! present tuner (same server, same visit).

use confluo_engine::tuner::Tuner;
use std::time::{Duration, Instant};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }
    fn log_between(&mut self, lo: f64, hi: f64) -> f64 {
        (lo.ln() + self.next() * (hi.ln() - lo.ln())).exp()
    }
}

#[derive(Clone)]
struct Server {
    link: f64,
    per_conn: f64,
    max_conns: usize,
    ramp: f64,
    noise: f64,
    size: f64,
}

fn server(seed: u64) -> Server {
    let mut r = Rng(seed);
    let link = r.log_between(5.0, 500.0);
    let per_conn = if r.next() < 0.5 { r.log_between(0.3, 20.0) } else { link };
    let max_conns =
        if r.next() < 0.4 { [2, 3, 4, 6, 8, 10, 16, 20][(r.next() * 8.0) as usize % 8] } else { 64 };
    Server {
        link,
        per_conn,
        max_conns,
        ramp: r.log_between(0.2, 3.0),
        noise: 0.02 + r.next() * 0.13,
        size: r.log_between(100.0, 2000.0),
    }
}

/// One download; returns its time in seconds and the count the tuner settled on.
fn visit(s: &Server, start: usize, seed: u64) -> (f64, usize) {
    let mut rng = Rng(seed);
    let t0 = Instant::now();
    let mut now = t0;
    let mut tuner = Tuner::new(start, 32, now);
    let (dt, mut done, mut ages): (f64, f64, Vec<f64>) = (0.25, 0.0, Vec::new());
    let mut smooth = 0.0;
    while done < s.size && now.duration_since(t0) < Duration::from_secs(3600) {
        let want = tuner.target();
        let open = want.min(s.max_conns);
        if want > s.max_conns {
            tuner.refused(now, open, false);
        }
        ages.truncate(open);
        while ages.len() < open {
            ages.push(0.0);
        }
        let sum: f64 = ages.iter().map(|a| s.per_conn.min(s.link) * (a / s.ramp).min(1.0)).sum();
        let sample = s.link.min(sum) * (1.0 + s.noise * (rng.next() * 2.0 - 1.0));
        smooth = if smooth == 0.0 { sample } else { smooth * 0.5 + sample * 0.5 };
        done += sample * dt;
        for a in &mut ages {
            *a += dt;
        }
        now += Duration::from_secs_f64(dt);
        tuner.tick(now, smooth, sample, open, false);
    }
    (now.duration_since(t0).as_secs_f64(), tuner.target())
}

#[derive(Clone, Copy)]
enum Policy {
    Present,
    /// Start where the last visit settled.
    Remember,
    /// Thompson sampling over the starting counts a factor of two around the last settled one.
    Thompson,
}

fn run_policy(p: Policy, s: &Server, seed: u64, visits: usize) -> Vec<f64> {
    let mut rng = Rng(seed ^ 0xABCD);
    let mut times = Vec::new();
    let mut settled = 8usize;
    // Posterior of (mean speed relative to the best seen, count) per arm.
    let arms = [1usize, 2, 4, 8, 16, 32];
    let mut post = [(0.0f64, 0u32); 6];
    let mut best_speed = 0.0f64;
    for v in 0..visits {
        let start = match p {
            Policy::Present => 8,
            Policy::Remember => settled,
            Policy::Thompson if v == 0 => 8,
            Policy::Thompson => {
                let near = |i: usize| arms[i] * 2 >= settled && arms[i] <= settled * 2;
                let mut best = (f64::MIN, 8);
                for (i, a) in arms.iter().enumerate().filter(|(i, _)| near(*i)) {
                    let (m, n) = post[i];
                    let sd = 0.3 / f64::from(n + 1).sqrt();
                    let draw = if n == 0 { 1.0 } else { m }
                        + sd * (rng.next() + rng.next() + rng.next() - 1.5) * 2.0;
                    if draw > best.0 {
                        best = (draw, *a);
                    }
                }
                best.1
            }
        };
        let (t, end) = visit(s, start, seed.wrapping_add(v as u64 * 7919));
        times.push(t);
        settled = end;
        let speed = s.size / t;
        best_speed = best_speed.max(speed);
        if let Some(i) = arms.iter().position(|a| *a == start) {
            let (m, n) = post[i];
            post[i] = ((m * f64::from(n) + speed / best_speed) / f64::from(n + 1), n + 1);
        }
    }
    times
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let first: u64 = a[1].parse().unwrap();
    let count: u64 = a[2].parse().unwrap();
    let visits: usize = a.get(3).map_or(6, |v| v.parse().unwrap());
    println!("servers {count} (seeds {first}..{}), {visits} visits each", first + count - 1);
    for (name, p) in [("remember", Policy::Remember), ("thompson", Policy::Thompson)] {
        let (mut sum_p, mut sum_c, mut n, mut lost, mut worst, mut won) =
            (0.0, 0.0, 0usize, 0usize, 0.0f64, 0usize);
        let (mut per_server_win, mut per_server_loss) = (0usize, 0usize);
        for seed in first..first + count {
            let s = server(seed);
            let base = run_policy(Policy::Present, &s, seed, visits);
            let cand = run_policy(p, &s, seed, visits);
            let (tb, tc): (f64, f64) = (base.iter().sum(), cand.iter().sum());
            if tc < tb * 0.98 {
                per_server_win += 1;
            } else if tc > tb * 1.02 {
                per_server_loss += 1;
            }
            for (b, c) in base.iter().zip(&cand) {
                sum_p += b;
                sum_c += c;
                n += 1;
                if *c > b * 1.02 {
                    lost += 1;
                }
                if *c < b * 0.98 {
                    won += 1;
                }
                worst = worst.max(c / b);
            }
        }
        println!(
            "{name}: mean visit {:.2} s against {:.2} s present ({:+.1} %); visits won {won}, lost {lost} of {n} (beyond 2 %); worst visit {:.2}x; servers better {per_server_win}, worse {per_server_loss} of {count} (beyond 2 % over all visits)",
            sum_c / n as f64,
            sum_p / n as f64,
            (sum_c / sum_p - 1.0) * 100.0,
            worst
        );
    }
}
