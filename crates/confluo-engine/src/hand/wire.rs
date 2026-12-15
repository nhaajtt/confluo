//! Frames and the offer: everything on the wire, with the limit of each part.
//!
//! A frame is a type byte, a length (4 bytes, big endian) and a body. The length is checked
//! against the limit of its type before one byte is allocated; the body is read in steps, so
//! that a sender who claims a large frame and sends nothing holds nothing. A frame must be
//! complete within [`FRAME_TIME`] plus its length at [`MIN_RATE`]; the wait for a first byte
//! has the limit the caller gives it.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{FRAME_TIME, MAX_NAME, MAX_PIECE, MAX_SIZE, MIN_PIECE, MIN_RATE};

pub const HELLO: u8 = 1;
pub const WELCOME: u8 = 2;
pub const OFFER: u8 = 3;
pub const ACCEPT: u8 = 4;
pub const DECLINE: u8 = 5;
pub const WANT: u8 = 6;
pub const PIECE: u8 = 7;
pub const HASH: u8 = 8;
pub const DONE: u8 = 9;
pub const VERDICT: u8 = 10;
/// The receiver has put the whole file in its place (sent after a good verdict, nothing in the body).
pub const PLACED: u8 = 11;

/// A request: what (0 a piece, 1 the hash of a piece) and which piece. 5 bytes.
pub const WANT_PIECE: u8 = 0;
pub const WANT_HASH: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// The other side closed, or the connection broke.
    Closed,
    /// No first byte in time, or the frame was not complete in time.
    Slow,
    /// A type that is not allowed here, a length over the limit of its type, or a wrong length.
    Bad,
}

/// The shortest and longest body a frame of this type may have (`piece` is the piece size of the
/// offer). A type with one length has the same number twice, so that no caller can forget to
/// check it and then index into a body that is shorter than it expected.
pub fn len_range(ty: u8, piece: u32) -> Option<(usize, usize)> {
    Some(match ty {
        HELLO => (65, 65),
        WELCOME => (64, 64),
        OFFER => (13, 12 + MAX_NAME),
        ACCEPT | DECLINE => (0, 0),
        WANT => (5, 5),
        PIECE => (37, 36 + piece as usize),
        HASH => (36, 36),
        DONE => (32, 32),
        VERDICT => (1, 1),
        PLACED => (0, 0),
        _ => return None,
    })
}

/// The most bytes a body of this type may have.
pub fn max_len(ty: u8, piece: u32) -> Option<usize> {
    len_range(ty, piece).map(|(_, max)| max)
}

#[derive(Debug)]
pub struct Frame {
    pub ty: u8,
    pub body: Vec<u8>,
}

/// Reads one frame. `allowed` lists the types that may come now, `exact` the one length a body
/// must have if the caller knows it (on top of the range its type has), `first_wait` how long to wait for its first byte.
pub async fn read_frame<R: AsyncRead + Unpin>(
    r: &mut R,
    allowed: &[u8],
    piece: u32,
    exact: Option<usize>,
    first_wait: Option<Duration>,
) -> Result<Frame, WireError> {
    let mut head = [0u8; 5];
    let first = async { r.read_exact(&mut head[..1]).await };
    match first_wait {
        Some(d) => tokio::time::timeout(d, first).await.map_err(|_| WireError::Slow)?,
        None => first.await,
    }
    .map_err(|_| WireError::Closed)?;
    tokio::time::timeout(FRAME_TIME, r.read_exact(&mut head[1..]))
        .await
        .map_err(|_| WireError::Slow)?
        .map_err(|_| WireError::Closed)?;
    let ty = head[0];
    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    let (least, limit) = len_range(ty, piece).filter(|_| allowed.contains(&ty)).ok_or(WireError::Bad)?;
    if len < least || len > limit || exact.is_some_and(|e| e != len) {
        return Err(WireError::Bad);
    }
    let budget = FRAME_TIME + Duration::from_secs((len as u64).div_ceil(MIN_RATE));
    let body = tokio::time::timeout(budget, async {
        let mut body = Vec::new();
        while body.len() < len {
            let at = body.len();
            body.resize(at + (len - at).min(256 * 1024), 0);
            r.read_exact(&mut body[at..]).await.map_err(|_| WireError::Closed)?;
        }
        Ok(body)
    })
    .await
    .map_err(|_| WireError::Slow)??;
    Ok(Frame { ty, body })
}

pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, ty: u8, parts: &[&[u8]]) -> Result<(), WireError> {
    write_frame_within(w, ty, parts, super::STALL).await
}

/// How long a frame of `len` body bytes may take to leave: [`FRAME_TIME`] plus its length at
/// [`MIN_RATE`], the same rule the reader of a frame follows.
pub fn frame_budget(len: usize) -> Duration {
    FRAME_TIME + Duration::from_secs((len as u64).div_ceil(MIN_RATE))
}

/// Writes a frame; a reader that takes it slower than `limit` is gone as far as this transfer goes.
pub async fn write_frame_within<W: AsyncWrite + Unpin>(
    w: &mut W,
    ty: u8,
    parts: &[&[u8]],
    limit: Duration,
) -> Result<(), WireError> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let mut head = [ty, 0, 0, 0, 0];
    head[1..].copy_from_slice(&(len as u32).to_be_bytes());
    let io = async {
        w.write_all(&head).await?;
        for p in parts {
            w.write_all(p).await?;
        }
        w.flush().await
    };
    tokio::time::timeout(limit, io).await.map_err(|_| WireError::Slow)?.map_err(|_| WireError::Closed)
}

/// What the sender says about the file; nothing more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub name: String,
    pub size: u64,
    pub piece: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OfferError {
    #[error("the file is empty")]
    Empty,
    #[error("the file is larger than 16 TiB")]
    TooLarge,
    #[error("the name is missing or too long")]
    Name,
    #[error("the piece size does not fit the file size")]
    Piece,
    #[error("it is not an offer")]
    Malformed,
}

/// The piece size for a file: 1 MiB, doubling for files over 4 GiB, at most 16 MiB, so that a
/// file has at most 2^20 pieces and the sender's list of piece hashes at most 32 MiB.
pub fn piece_size_for(size: u64) -> u32 {
    let mut p = u64::from(MIN_PIECE);
    while p < u64::from(MAX_PIECE) && size / p > 4096 {
        p <<= 1;
    }
    p as u32
}

impl Offer {
    pub fn new(name: String, size: u64) -> Result<Self, OfferError> {
        let mut name = name;
        if name.len() > MAX_NAME {
            let mut cut = MAX_NAME;
            while !name.is_char_boundary(cut) {
                cut -= 1;
            }
            name.truncate(cut);
        }
        Self::check(name, size, piece_size_for(size))
    }

    fn check(name: String, size: u64, piece: u32) -> Result<Self, OfferError> {
        if size == 0 {
            return Err(OfferError::Empty);
        }
        if size > MAX_SIZE {
            return Err(OfferError::TooLarge);
        }
        if name.is_empty() || name.len() > MAX_NAME {
            return Err(OfferError::Name);
        }
        if piece != piece_size_for(size) {
            return Err(OfferError::Piece);
        }
        Ok(Self { name, size, piece })
    }

    pub fn count(&self) -> u32 {
        self.size.div_ceil(u64::from(self.piece)) as u32
    }

    pub fn piece_len(&self, index: u32) -> usize {
        let start = u64::from(index) * u64::from(self.piece);
        (self.size - start).min(u64::from(self.piece)) as usize
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + self.name.len());
        out.extend_from_slice(&self.piece.to_be_bytes());
        out.extend_from_slice(&self.size.to_be_bytes());
        out.extend_from_slice(self.name.as_bytes());
        out
    }

    pub fn parse(body: &[u8]) -> Result<Self, OfferError> {
        if body.len() < 13 || body.len() > 12 + MAX_NAME {
            return Err(OfferError::Malformed);
        }
        let piece = u32::from_be_bytes(body[..4].try_into().map_err(|_| OfferError::Malformed)?);
        let size = u64::from_be_bytes(body[4..12].try_into().map_err(|_| OfferError::Malformed)?);
        let name = String::from_utf8(body[12..].to_vec()).map_err(|_| OfferError::Name)?;
        Self::check(name, size, piece)
    }
}

/// For the fuzzers: whatever the bytes are, the offer parser and the frame reader return, and
/// what the parser accepts is within every limit.
#[doc(hidden)]
pub fn fuzz_offer(data: &[u8]) {
    if let Ok(o) = Offer::parse(data) {
        assert!(o.size >= 1 && o.size <= MAX_SIZE && !o.name.is_empty() && o.name.len() <= MAX_NAME);
        assert!(u64::from(o.count()) <= 1 << 20 && o.piece_len(o.count() - 1) >= 1);
        assert_eq!(Offer::parse(&o.encode()), Ok(o));
    }
}

#[doc(hidden)]
pub fn fuzz_frames(data: &[u8]) {
    thread_local! {
        static RT: tokio::runtime::Runtime =
            tokio::runtime::Builder::new_current_thread().enable_time().build().expect("runtime");
    }
    RT.with(|rt| {
        rt.block_on(async {
            let mut r = data;
            let all = [HELLO, WELCOME, OFFER, ACCEPT, DECLINE, WANT, PIECE, HASH, DONE, VERDICT, PLACED];
            while let Ok(f) = read_frame(&mut r, &all, MIN_PIECE, None, Some(Duration::from_millis(50))).await
            {
                assert!(f.body.len() <= max_len(f.ty, MIN_PIECE).expect("allowed type"));
            }
        })
    });
    // And through what uses a frame: the sender's reading of requests, the receiver's of pieces.
    super::send::fuzz_requests(data);
    super::receive::fuzz_lane(data);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn piece_sizes_keep_the_count_and_the_lists_bounded() {
        assert_eq!(piece_size_for(1), MIN_PIECE);
        assert_eq!(piece_size_for(4 << 30), MIN_PIECE);
        assert_eq!(piece_size_for((4 << 30) + (1 << 20)), MIN_PIECE * 2);
        for size in [1u64, 1 << 20, 1 << 32, 1 << 40, super::MAX_SIZE] {
            let o = Offer::new("a".into(), size).unwrap();
            assert!(o.count() <= 1 << 20, "{size}");
            assert!(o.piece <= MAX_PIECE);
            assert!((0..o.count().min(3)).map(|i| o.piece_len(i) as u64).sum::<u64>() <= size);
        }
        let last = Offer::new("a".into(), (3 << 20) + 5).unwrap();
        assert_eq!((last.count(), last.piece_len(3)), (4, 5));
    }

    #[test]
    fn an_offer_over_a_limit_is_refused() {
        let ok = Offer::new("a.bin".into(), 10).unwrap().encode();
        assert!(Offer::parse(&ok).is_ok());
        let mut over = ok.clone();
        over.truncate(12);
        assert_eq!(Offer::parse(&over), Err(OfferError::Malformed));
        assert_eq!(Offer::parse(&vec![b'a'; 12 + MAX_NAME + 1]), Err(OfferError::Malformed));
        let mut zero = Offer::new("a".into(), 10).unwrap().encode();
        zero[4..12].copy_from_slice(&0u64.to_be_bytes());
        assert_eq!(Offer::parse(&zero), Err(OfferError::Empty));
        let mut huge = ok.clone();
        huge[4..12].copy_from_slice(&(MAX_SIZE + 1).to_be_bytes());
        assert_eq!(Offer::parse(&huge), Err(OfferError::TooLarge));
        let mut piece = ok.clone();
        piece[..4].copy_from_slice(&(MIN_PIECE / 2).to_be_bytes());
        assert_eq!(Offer::parse(&piece), Err(OfferError::Piece));
        let mut bad_utf8 = ok;
        bad_utf8.push(0xff);
        assert_eq!(Offer::parse(&bad_utf8), Err(OfferError::Name));
    }

    #[tokio::test]
    async fn frames_over_their_limit_are_refused_before_anything_is_read() {
        let mut wire = vec![WANT];
        wire.extend_from_slice(&6u32.to_be_bytes());
        assert_eq!(
            read_frame(&mut &wire[..], &[WANT], MIN_PIECE, None, None).await.unwrap_err(),
            WireError::Bad
        );
        let mut huge = vec![PIECE];
        huge.extend_from_slice(&(u32::MAX).to_be_bytes());
        assert_eq!(
            read_frame(&mut &huge[..], &[PIECE], MIN_PIECE, None, None).await.unwrap_err(),
            WireError::Bad
        );
        // A type that is not allowed now, and one that does not exist.
        let mut other = vec![DONE, 0, 0, 0, 32];
        other.extend_from_slice(&[0; 32]);
        assert_eq!(
            read_frame(&mut &other[..], &[WANT], MIN_PIECE, None, None).await.unwrap_err(),
            WireError::Bad
        );
        assert_eq!(
            read_frame(&mut &[99u8, 0, 0, 0, 0][..], &[WANT], MIN_PIECE, None, None).await.unwrap_err(),
            WireError::Bad
        );
        // A body shorter than it says: the connection ended.
        let cut = [WANT, 0, 0, 0, 5, 1, 2];
        assert_eq!(
            read_frame(&mut &cut[..], &[WANT], MIN_PIECE, None, None).await.unwrap_err(),
            WireError::Closed
        );
    }

    #[tokio::test]
    async fn a_frame_that_never_completes_ends_on_time() {
        let (mut a, _b) = tokio::io::duplex(64);
        let started = tokio::time::Instant::now();
        tokio::time::pause();
        // First byte arrives, then nothing: ends after FRAME_TIME, not never.
        let (mut w, mut r) = tokio::io::duplex(64);
        w.write_all(&[WANT, 0]).await.unwrap();
        let res = read_frame(&mut r, &[WANT], MIN_PIECE, None, None).await;
        assert_eq!(res.unwrap_err(), WireError::Slow);
        assert!(started.elapsed() >= FRAME_TIME);
        assert!(started.elapsed() < FRAME_TIME + Duration::from_secs(1), "{:?}", started.elapsed());
        let none = read_frame(&mut a, &[WANT], MIN_PIECE, None, Some(Duration::from_secs(1))).await;
        assert_eq!(none.unwrap_err(), WireError::Slow);
    }
}
