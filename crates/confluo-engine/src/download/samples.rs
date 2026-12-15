//! Small byte samples that show whether two sources, or a source and the bytes
//! already on disk, hold the same file.

use super::*;

pub(super) async fn fetch_bytes(
    bind: Option<&BindSpec>,
    url: &Url,
    opts: &RequestOptions,
    start: u64,
    len: u64,
) -> Result<Vec<u8>> {
    let mut slot = None;
    let ask = Ask { range: Some((start, Some(start + len - 1))), if_range: None };
    let fetched = http::get(&mut slot, bind, url, opts, &ask).await?;
    http::check_status(&fetched.response)?;
    if fetched.response.status() != StatusCode::PARTIAL_CONTENT {
        return Err(Error::Protocol("no range support".into()));
    }
    // One byte more than asked for is enough to tell a wrong answer; reading on would
    // let a server fill memory.
    let limited = http_body_util::Limited::new(fetched.response.into_body(), len as usize + 1);
    let body = tokio::time::timeout(opts.header_timeout, limited.collect())
        .await
        .map_err(|_| Error::Timeout("sample"))?
        .map_err(|_| Error::Protocol("oversized sample".into()))?;
    let bytes = body.to_bytes();
    if bytes.len() as u64 != len {
        return Err(Error::Protocol("short sample".into()));
    }
    Ok(bytes.to_vec())
}

/// What is known about whether a second link serves the same bytes as the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sameness {
    /// Both state the same SHA-256 of the whole file.
    Proven,
    /// Same size, ranges work and three small samples agree. Nothing more: a different
    /// file can agree in three 4 KiB places. Such a link takes over when the first fails, but
    /// without a checksum of the whole file it never finishes what the first link began: the
    /// download starts again from zero on it (or, with much already done, waits for the person
    /// to say so), so the file is never part one file and part another. With a checksum, it
    /// goes on from where the first stopped and the check at the end decides.
    Plausible,
    Different,
}

/// Compares `mirror` with `primary`.
pub(super) async fn same_content(
    bind: Option<&BindSpec>,
    primary: &Probe,
    mirror: &Probe,
    opts: &RequestOptions,
) -> Result<Sameness> {
    let Some(size) = primary.size else { return Ok(Sameness::Different) };
    if mirror.size != Some(size) || !mirror.ranges {
        return Ok(Sameness::Different);
    }
    if let (Some(a), Some(b)) = (&primary.sha256, &mirror.sha256) {
        return Ok(if a == b { Sameness::Proven } else { Sameness::Different });
    }
    let len = SAMPLE_LEN.min(size);
    for start in [0, (size - len) / 2, size - len] {
        let (a, b) = tokio::join!(
            fetch_bytes(bind, &primary.url, opts, start, len),
            fetch_bytes(bind, &mirror.url, opts, start, len)
        );
        if a? != b? {
            return Ok(Sameness::Different);
        }
    }
    Ok(Sameness::Plausible)
}

/// Whether the server's validators show that a journal's bytes belong to the file it serves now.
pub(super) fn vouched_for(j: &Journal, p: &Probe) -> bool {
    matches!((&j.etag, &p.etag), (Some(_), Some(_)))
        || matches!((&j.last_modified, &p.last_modified), (Some(_), Some(_)))
}

/// Compares bytes already on disk with what the server sends for the same places:
/// the start and the end of the first and the last stretch received. A sample that
/// cannot be fetched proves nothing, so the bytes are kept as before.
pub(super) async fn still_the_same(
    bind: Option<&BindSpec>,
    primary: &Probe,
    opts: &RequestOptions,
    part: &Path,
    done: &RangeSet,
) -> bool {
    let spans = done.spans();
    let (Some(&(a, b)), Some(&(c, d))) = (spans.first(), spans.last()) else { return true };
    let mut places = vec![(a, SAMPLE_LEN.min(b - a)), (d - SAMPLE_LEN.min(d - c), SAMPLE_LEN.min(d - c))];
    places.dedup();
    for (start, len) in places {
        let Ok(theirs) = fetch_bytes(bind, &primary.url, opts, start, len).await else { return true };
        match disk::read_at(part, start, len) {
            Ok(ours) if ours == theirs => {}
            Ok(_) => return false,
            Err(_) => return true,
        }
    }
    true
}
