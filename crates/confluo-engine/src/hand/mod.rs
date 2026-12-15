//! Hand over: one file from one PC to another over ordinary TLS 1.3 connections, one for
//! each pair of networks.
//!
//! The sender listens only on the addresses of the networks the person ticked, after the
//! person asked for it, and shows a code. Whoever holds the code can take the file once.
//!
//! Who may knock, in order (each step has its limit, written beside the code that enforces it):
//!
//! 1. The name in the ClientHello is derived from the secret. A connection with another name
//!    is closed without one byte in answer (`send::meet`).
//! 2. Of the connections waiting for a proof there are at most [`MAX_PENDING`], at most
//!    [`MAX_PER_ADDRESS`] from one address, each for at most [`PROOF_TIME`]; when the table is
//!    full the oldest is dropped (`send::Admission`).
//! 3. TLS 1.3 with `X25519MLKEM768` only; the proof binds the secret to this very connection.
//! 4. The first receiver who proves gets a token; later connections need secret and token.
//!
//! Everything a stranger sends is checked against a limit before anything is allocated for it
//! (`wire`), is never written to a log, and is never used as a path (`receive::clean_name`).

use std::fs::File;
use std::io;
use std::time::Duration;

mod addrs;
mod code;
mod crypto;
mod receive;
mod send;
mod timeline;
pub(crate) mod wire;

#[cfg(test)]
mod review_silent;
#[cfg(test)]
mod tests;

pub use addrs::{Network, networks};
pub use code::{Code, CodeError};
pub use receive::{Asked, Decision, Progress, ReceiveOptions, Received, Via, receive};
#[doc(hidden)]
pub use receive::{fuzz_lane, fuzz_list};
#[doc(hidden)]
pub use send::fuzz_requests;
pub use send::{EndReason, Offering, SendConfig, State, offerings_started, start as offer};
#[doc(hidden)]
pub use timeline::mark as mark_time;
pub use wire::{Offer, OfferError, piece_size_for};
#[doc(hidden)]
pub use wire::{fuzz_frames, fuzz_offer};

/// For the fuzzers: any text either is refused or is a code that reads back as itself.
#[doc(hidden)]
pub fn fuzz_code(data: &[u8]) {
    if let Ok(c) = Code::parse(&String::from_utf8_lossy(data)) {
        assert_eq!(Code::parse(&c.to_text()), Ok(c.clone()));
        assert!(c.addrs().len() <= MAX_ADDRS);
    }
}

/// How long a code works.
pub const CODE_LIFE: Duration = Duration::from_secs(15 * 60);
/// A transfer that makes no progress for this long ends. The life of a code does not count once
/// the receiver has said yes.
pub const STALL: Duration = Duration::from_secs(120);
/// From the first byte of a connection to a proven secret.
pub const PROOF_TIME: Duration = Duration::from_secs(5);
/// Connections waiting for a proof, over all addresses; the oldest is dropped when it is full.
pub const MAX_PENDING: usize = 8;
/// Connections waiting for a proof from one address; a further one is closed at once.
pub const MAX_PER_ADDRESS: usize = 2;
/// Proven connections of one transfer, the first one included.
pub const MAX_CONNECTIONS: usize = 8;
/// Requests the receiver keeps outstanding on one connection.
pub const MAX_DEPTH: usize = 16;
/// Addresses in a code.
pub const MAX_ADDRS: usize = 4;
/// The most a file can have: 2^44 bytes.
pub const MAX_SIZE: u64 = 1 << 44;
/// Longest file name in an offer, in bytes.
pub const MAX_NAME: usize = 255;
/// Smallest and largest piece.
pub const MIN_PIECE: u32 = 1 << 20;
pub const MAX_PIECE: u32 = 1 << 24;
/// Bytes of pieces the sender holds in memory at one time, over all connections.
pub const MAX_INFLIGHT: usize = 64 << 20;
/// A connection that has said nothing for this long while pieces are expected is dead.
pub const LINK_IDLE: Duration = Duration::from_secs(4);
/// A frame must be complete this long after its first byte, plus its length at [`MIN_RATE`].
pub const FRAME_TIME: Duration = Duration::from_secs(5);
/// Slowest rate a frame body may arrive at, in bytes a second.
pub const MIN_RATE: u64 = 32 * 1024;
/// The receiver says a sender cannot be reached after this long.
pub const REACH_TIME: Duration = Duration::from_secs(10);

/// Why a hand over did not happen, in words fit for the window. Never holds what a stranger sent.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("That code is not valid: {0}")]
    Code(#[from] CodeError),
    #[error(
        "The other PC could not be reached at the addresses in the code. Both PCs need a direct way to each other (the same network)."
    )]
    Unreachable,
    #[error(
        "The other PC did not accept the proof. The code may be used up, wrong, or from a different version of Confluo."
    )]
    Refused,
    #[error("The sender sent something that is not part of a hand over, so it was stopped.")]
    Protocol,
    #[error(
        "The other PC is gone: the connection broke. What arrived is kept; ask for a new code to continue."
    )]
    Gone,
    #[error("The sender's offer is not acceptable: {0}")]
    Offer(#[from] OfferError),
    #[error("You declined the file.")]
    Declined,
    #[error("The transfer was stopped.")]
    Stopped,
    #[error("There is not enough free space for this file.")]
    NoSpace,
    #[error("A piece arrived wrong and was not used; the sender may have a damaged file.")]
    Corrupt,
    #[error("The file did not arrive whole, so it was not kept. Ask for a new code and try again.")]
    NotWhole,
    #[error(
        "Every connection to the other PC is gone. What arrived is kept; ask for a new code to continue."
    )]
    LinksDown,
    #[error("The other PC stopped answering.")]
    Stalled,
    #[error("The code ran out of time.")]
    Expired,
    #[error("This PC cannot take part in a hand over: {0}")]
    Local(String),
    #[error("The file cannot be read or written: {0}")]
    Disk(#[from] io::Error),
}

impl Error {
    /// A fixed word for the reason, for a window that says it in its own language. It carries nothing
    /// a stranger sent. `err.disk` and `err.local` have details (`to_string`) that stay as they are.
    pub fn reason(&self) -> &'static str {
        match self {
            Error::Code(_) => "errCode",
            Error::Unreachable => "errUnreachable",
            Error::Refused => "errRefused",
            Error::Protocol => "errProtocol",
            Error::Gone => "errGone",
            Error::Offer(_) => "errOffer",
            Error::Declined => "errDeclined",
            Error::Stopped => "errStopped",
            Error::NoSpace => "errNoSpace",
            Error::Corrupt => "errCorrupt",
            Error::NotWhole => "errNotWhole",
            Error::LinksDown => "errLinksDown",
            Error::Stalled => "errStalled",
            Error::Expired => "errExpired",
            Error::Local(_) => "errLocal",
            Error::Disk(_) => "errDisk",
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Reads exactly `buf.len()` bytes at `offset`.
pub(crate) fn read_exact_at(file: &File, buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    let mut got = 0;
    while got < buf.len() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, &mut buf[got..], offset)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, &mut buf[got..], offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        got += n;
        offset += n as u64;
    }
    Ok(())
}

/// Compares two byte strings in a time that does not depend on where they differ (the comparison
/// of `blake3::Hash` is constant-time, so both sides are hashed first; lengths may differ).
pub(crate) fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    blake3::hash(a) == blake3::hash(b)
}
