//! Repair by piece: where a Metalink lists a hash for each piece of the file, the pieces
//! of the finished file are checked, and only the bad ones are fetched again, one
//! verified piece at a time. The address that sent each bad piece is named.

use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use confluo_net::BindSpec;
use http_body_util::BodyExt;
use tokio::sync::watch;
use url::Url;

use super::metalink::Pieces;
use crate::disk;
use crate::download::Command;
use crate::hash;
use crate::http::{self, Ask, Conn, RequestOptions};

/// Most stretches kept (and written to the resume record).
pub const MAX_SPANS: usize = 20_000;

/// Which server (named `host:port`) wrote each stretch of the file. Kept in the resume
/// record, so a file brought over several runs is still told about whole.
#[derive(Debug, Default, Clone)]
pub struct Provenance {
    spans: Vec<(u64, u64, usize)>,
    labels: Vec<String>,
    /// Some stretches were written by a run that did not keep this: who sent them is not known.
    pub incomplete: bool,
}

impl Provenance {
    /// Continues the record of an earlier run. `had_bytes` says some bytes are already on disk.
    pub fn resumed(earlier: Option<&[(u64, u64, String)]>, had_bytes: bool) -> Self {
        let mut p = Provenance::default();
        match earlier {
            Some(spans) => {
                for (a, l, h) in spans {
                    p.note(*a, *l, h);
                }
            }
            None => p.incomplete = had_bytes,
        }
        p
    }

    pub fn note(&mut self, start: u64, len: u64, source: &str) {
        let id = match self.labels.iter().position(|l| l == source) {
            Some(i) => i,
            None => {
                self.labels.push(source.to_string());
                self.labels.len() - 1
            }
        };
        if let Some(last) = self.spans.last_mut()
            && last.2 == id
            && last.0 + last.1 == start
        {
            last.1 += len;
            return;
        }
        if self.spans.len() >= MAX_SPANS {
            self.incomplete = true;
            return;
        }
        self.spans.push((start, len, id));
    }

    /// Servers that wrote any byte of `[a, b)`; empty when an earlier run wrote it all.
    pub fn who(&self, a: u64, b: u64) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for &(s, l, id) in &self.spans {
            if s < b && s + l > a && !out.contains(&self.labels[id]) {
                out.push(self.labels[id].clone());
            }
        }
        out
    }

    /// Every server that sent a byte of the file, and whether that is the whole truth.
    pub fn senders(&self) -> (Vec<String>, bool) {
        (self.labels.clone(), !self.incomplete)
    }

    /// For the resume record; `None` when it is not complete.
    pub fn to_record(&self) -> Option<Vec<(u64, u64, String)>> {
        (!self.incomplete)
            .then(|| self.spans.iter().map(|&(a, l, id)| (a, l, self.labels[id].clone())).collect())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Pieces that did not match.
    pub bad: usize,
    /// All pieces of the file.
    pub pieces: usize,
    /// Of the bad ones, pieces now right.
    pub fixed: usize,
    /// Servers that sent bad pieces, with how many.
    pub culprits: Vec<(String, usize)>,
    /// Pieces written back (the file changed).
    pub changed: bool,
    /// More than half of the pieces were bad: the list is stale or wrong, nothing was fetched.
    pub stale: bool,
    /// Three pieces in a row that no source could deliver: the rest was not tried.
    pub gave_up: bool,
    /// The user paused or cancelled while this ran.
    pub stopped: Option<Command>,
}

/// A source of the file: where it is served now, and how it is named in words.
#[derive(Debug, Clone)]
pub struct Item {
    pub url: Url,
    /// `host` or `host:port`, the same name provenance uses.
    pub host: String,
}

/// Pieces in a row that no source can deliver before repair gives up.
pub const GIVE_UP_AFTER: usize = 3;

/// What repair listens to and tells: pause and cancel, and how far it is.
pub struct Ctl<'a> {
    pub command: &'a mut watch::Receiver<Command>,
    pub progress: &'a mut (dyn FnMut(u64) + Send),
}

impl Ctl<'_> {
    fn stop(&self) -> Option<Command> {
        let c = *self.command.borrow();
        (c != Command::Run).then_some(c)
    }
}

async fn stopped(rx: &mut watch::Receiver<Command>) -> Command {
    loop {
        let c = *rx.borrow_and_update();
        if c != Command::Run {
            return c;
        }
        if rx.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

/// Which pieces of the file at `path` do not match. `None` when `stop` was raised.
pub fn bad_pieces(
    path: &Path,
    size: u64,
    p: &Pieces,
    stop: &AtomicBool,
    done: &AtomicU64,
) -> std::io::Result<Option<Vec<usize>>> {
    let mut bad = Vec::new();
    for i in 0..p.hashes.len() {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let (a, b) = p.span(i, size);
        let data = disk::read_at(path, a, b - a)?;
        if (data.len() as u64) != b - a || hash::bytes_digest(p.algorithm, &data) != p.hashes[i] {
            bad.push(i);
        }
        done.store(b, Ordering::Relaxed);
    }
    Ok(Some(bad))
}

/// A piece, fetched from `url`, that matches its hash; `None` when it did not arrive or
/// did not match.
async fn fetch_piece(
    slot: &mut Option<Conn>,
    bind: Option<&BindSpec>,
    url: &Url,
    opts: &RequestOptions,
    (a, b): (u64, u64),
    alg: hash::Algorithm,
    want: &str,
) -> Option<Vec<u8>> {
    let ask = Ask { range: Some((a, Some(b - 1))), if_range: None };
    let f = tokio::time::timeout(std::time::Duration::from_secs(30), http::get(slot, bind, url, opts, &ask))
        .await
        .ok()?
        .ok()?;
    if f.response.status().as_u16() != 206
        || http::content_range(&f.response).map(|(x, y, _)| (x, y)) != Some((a, b - 1))
    {
        *slot = None;
        return None;
    }
    let body = http_body_util::Limited::new(f.response.into_body(), (b - a) as usize);
    let bytes =
        tokio::time::timeout(std::time::Duration::from_secs(60), body.collect()).await.ok()?.ok()?.to_bytes();
    (bytes.len() as u64 == b - a && hash::bytes_digest(alg, &bytes) == want).then(|| bytes.to_vec())
}

/// The order in which sources are asked for a piece: those that did not send it first, the
/// same one again only after that. One list of sources, so an index means the same everywhere.
pub fn order(hosts: &[String], culprits: &[String]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..hosts.len()).filter(|s| !culprits.contains(&hosts[*s])).collect();
    order.extend((0..hosts.len()).filter(|s| culprits.contains(&hosts[*s])));
    order
}

/// Checks every piece and fetches the bad ones again from `sources` (the ones that did
/// not send a piece first), writing a piece only once it matches its hash. Pause and
/// cancel are honoured at every step.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    part: &Path,
    size: u64,
    p: &Pieces,
    sources: &[Item],
    provenance: &Provenance,
    bind: Option<BindSpec>,
    opts: &RequestOptions,
    ctl: &mut Ctl<'_>,
) -> std::io::Result<Report> {
    let mut rep = Report { pieces: p.hashes.len(), ..Report::default() };
    if let Some(c) = ctl.stop() {
        rep.stopped = Some(c);
        return Ok(rep);
    }
    let (path, pc) = (part.to_path_buf(), p.clone());
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicU64::new(0));
    let (stop2, done2) = (stop.clone(), done.clone());
    let mut job = tokio::task::spawn_blocking(move || bad_pieces(&path, size, &pc, &stop2, &done2));
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
    let checked = loop {
        tokio::select! {
            r = &mut job => break r.map_err(std::io::Error::other)??,
            _ = tick.tick() => (ctl.progress)(done.load(Ordering::Relaxed)),
            c = stopped(ctl.command) => {
                stop.store(true, Ordering::Relaxed);
                let _ = (&mut job).await;
                rep.stopped = Some(c);
                return Ok(rep);
            }
        }
    };
    let Some(bad) = checked else { return Ok(rep) };
    rep.bad = bad.len();
    if bad.is_empty() {
        return Ok(rep);
    }
    // A list that disagrees with most of the file is wrong about the file, not the file
    // about the list: nothing is fetched again.
    if bad.len() * 2 > p.hashes.len() {
        rep.stale = true;
        return Ok(rep);
    }
    for &i in &bad {
        let (a, b) = p.span(i, size);
        for host in provenance.who(a, b) {
            match rep.culprits.iter_mut().find(|(h, _)| *h == host) {
                Some(c) => c.1 += 1,
                None => rep.culprits.push((host, 1)),
            }
        }
    }
    let mut failed_in_a_row = 0;
    for &i in &bad {
        let (a, b) = p.span(i, size);
        (ctl.progress)(b);
        let culprits = provenance.who(a, b);
        let hosts: Vec<String> = sources.iter().map(|s| s.host.clone()).collect();
        let order = order(&hosts, &culprits);
        let mut got = false;
        for s in order {
            let mut slot: Option<Conn> = None;
            let fetched = tokio::select! {
                d = fetch_piece(&mut slot, bind.as_ref(), &sources[s].url, opts, (a, b), p.algorithm, &p.hashes[i]) => d,
                c = stopped(ctl.command) => {
                    rep.stopped = Some(c);
                    return Ok(rep);
                }
            };
            if let Some(data) = fetched {
                let mut f = std::fs::OpenOptions::new().write(true).open(part)?;
                f.seek(SeekFrom::Start(a))?;
                f.write_all(&data)?;
                f.sync_all()?;
                rep.fixed += 1;
                rep.changed = true;
                got = true;
                break;
            }
        }
        if got {
            failed_in_a_row = 0;
        } else {
            failed_in_a_row += 1;
            if failed_in_a_row >= GIVE_UP_AFTER {
                rep.gave_up = true;
                break;
            }
        }
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provenance_names_who_wrote_a_stretch() {
        let mut p = Provenance::default();
        p.note(0, 100, "a:1");
        p.note(100, 50, "a:1");
        p.note(150, 50, "b");
        assert_eq!(p.who(0, 150), vec!["a:1"]);
        assert_eq!(p.who(140, 160), vec!["a:1", "b"]);
        assert!(p.who(200, 300).is_empty());
        // The record survives a pause, and an older run without one makes the answer incomplete.
        let r = p.to_record().unwrap();
        let back = Provenance::resumed(Some(&r), true);
        assert_eq!(back.who(140, 160), vec!["a:1", "b"]);
        assert!(back.senders().1);
        assert!(!Provenance::resumed(None, true).senders().1);
        assert!(Provenance::resumed(None, false).senders().1);
    }
}
