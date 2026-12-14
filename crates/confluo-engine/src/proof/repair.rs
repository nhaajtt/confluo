//! Repair by piece: where a Metalink lists a hash for each piece of the file, the pieces
//! of the finished file are checked, and only the bad ones are fetched again, one
//! verified piece at a time. The address that sent each bad piece is named.

use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

use confluo_net::BindSpec;
use http_body_util::BodyExt;
use url::Url;

use super::metalink::Pieces;
use crate::disk;
use crate::hash;
use crate::http::{self, Ask, Conn, RequestOptions};

/// Which source (by index) wrote each stretch of the file in this run.
#[derive(Debug, Default, Clone)]
pub struct Provenance {
    spans: Vec<(u64, u64, usize)>,
}

impl Provenance {
    pub fn note(&mut self, start: u64, len: u64, source: usize) {
        if let Some(last) = self.spans.last_mut()
            && last.2 == source
            && last.0 + last.1 == start
        {
            last.1 += len;
            return;
        }
        self.spans.push((start, len, source));
    }

    /// Sources that wrote any byte of `[a, b)`; empty when an earlier run wrote it all.
    pub fn who(&self, a: u64, b: u64) -> Vec<usize> {
        let mut out = Vec::new();
        for &(s, l, src) in &self.spans {
            if s < b && s + l > a && !out.contains(&src) {
                out.push(src);
            }
        }
        out
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Pieces that did not match.
    pub bad: usize,
    /// Of those, pieces now right.
    pub fixed: usize,
    /// Hosts that sent bad pieces, with how many.
    pub culprits: Vec<(String, usize)>,
    /// Pieces written back (the file changed).
    pub changed: bool,
}

/// Which pieces of the file at `path` do not match.
pub fn bad_pieces(path: &Path, size: u64, p: &Pieces) -> std::io::Result<Vec<usize>> {
    let mut bad = Vec::new();
    for i in 0..p.hashes.len() {
        let (a, b) = p.span(i, size);
        let data = disk::read_at(path, a, b - a)?;
        if (data.len() as u64) != b - a || hash::bytes_digest(p.algorithm, &data) != p.hashes[i] {
            bad.push(i);
        }
    }
    Ok(bad)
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

/// Checks every piece and fetches the bad ones again from `sources` (the ones that did
/// not send a piece first), writing a piece only once it matches its hash.
pub struct Sources<'a> {
    /// Where each source serves the file now.
    pub urls: &'a [Url],
    /// How each is named in words (`host:port`), by the same index.
    pub hosts: &'a [String],
}

pub async fn run(
    part: &Path,
    size: u64,
    p: &Pieces,
    sources: &Sources<'_>,
    provenance: &Provenance,
    bind: Option<BindSpec>,
    opts: &RequestOptions,
) -> std::io::Result<Report> {
    let (path, pc) = (part.to_path_buf(), p.clone());
    let bad = tokio::task::spawn_blocking(move || bad_pieces(&path, size, &pc))
        .await
        .map_err(std::io::Error::other)??;
    let mut rep = Report { bad: bad.len(), ..Report::default() };
    if bad.is_empty() {
        return Ok(rep);
    }
    for &i in &bad {
        let (a, b) = p.span(i, size);
        for s in provenance.who(a, b) {
            let host = sources.hosts.get(s).cloned().unwrap_or_default();
            match rep.culprits.iter_mut().find(|(h, _)| *h == host) {
                Some(c) => c.1 += 1,
                None => rep.culprits.push((host, 1)),
            }
        }
    }
    for &i in &bad {
        let (a, b) = p.span(i, size);
        let culprits = provenance.who(a, b);
        // Another source first; the same one again only after that.
        let mut order: Vec<usize> = (0..sources.urls.len()).filter(|s| !culprits.contains(s)).collect();
        order.extend((0..sources.urls.len()).filter(|s| culprits.contains(s)));
        for s in order {
            let mut slot: Option<Conn> = None;
            if let Some(data) = fetch_piece(
                &mut slot,
                bind.as_ref(),
                &sources.urls[s],
                opts,
                (a, b),
                p.algorithm,
                &p.hashes[i],
            )
            .await
            {
                let mut f = std::fs::OpenOptions::new().write(true).open(part)?;
                f.seek(SeekFrom::Start(a))?;
                f.write_all(&data)?;
                f.sync_all()?;
                rep.fixed += 1;
                rep.changed = true;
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
        p.note(0, 100, 0);
        p.note(100, 50, 0);
        p.note(150, 50, 1);
        assert_eq!(p.who(0, 150), vec![0]);
        assert_eq!(p.who(140, 160), vec![0, 1]);
        assert_eq!(p.who(200, 300), Vec::<usize>::new());
    }
}
