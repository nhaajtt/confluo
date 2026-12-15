use std::io;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network: {0}")]
    Io(#[from] io::Error),
    #[error("http: {0}")]
    Http(#[from] hyper::Error),
    #[error("tls: {0}")]
    Tls(String),
    #[error("server answered {code}")]
    Status { code: u16, retry_after: Option<Duration> },
    #[error("invalid url: {0}")]
    InvalidUrl(String),
    #[error("too many redirects")]
    TooManyRedirects,
    #[error("timed out waiting for {0}")]
    Timeout(&'static str),
    #[error("unexpected response: {0}")]
    Protocol(String),
    #[error("the file changed on the server while downloading")]
    FileChanged,
    #[error("the link expired and could not be refreshed")]
    LinkExpired,
    /// Not a failure: the download is to start again from the beginning on another link (the
    /// text is that link). The first link's part is already deleted when this is returned.
    #[error("starting again from another link")]
    OtherLink(String),
    #[error("disk: {0}")]
    Disk(io::Error),
    #[error("not enough free space: need {need} bytes, {free} available")]
    DiskFull { need: u64, free: u64 },
    /// The drive's file system cannot hold one file this large (FAT32 stops below 4 GiB).
    #[error(
        "this drive cannot hold one file of {size} bytes (FAT32 stops below 4 GiB); choose a folder on another drive"
    )]
    TooBigForDrive { size: u64 },
    #[error("{}", integrity_words(expected, actual, whose.as_deref()))]
    Integrity {
        expected: String,
        actual: String,
        /// The store that lists the hash, when it is not a hash the user typed or the server sent.
        whose: Option<String>,
        /// Where the file that did not match was kept, under a name that says so.
        kept: Option<std::path::PathBuf>,
    },
    /// A minisign key the user gave does not stand behind the file.
    #[error("the file does not match the signature beside it, checked with {whose}")]
    SignatureMismatch {
        whose: String,
        /// Where the file that did not match was kept, under a name that says so.
        kept: Option<std::path::PathBuf>,
    },
    /// "Only post-quantum connections" is on and this connection would not be one.
    #[error("only post-quantum connections are allowed, and {0}")]
    NotPostQuantum(String),
    #[error("no usable network interface")]
    NoRoute,
    #[error("the server kept failing: {0}")]
    GaveUp(String),
    #[error("proxy: {0}")]
    Proxy(String),
    #[error("the proxy wants a name and password, or refused the ones given")]
    ProxyAuth,
    #[error("this network asks you to sign in first: a web page came back instead of the file")]
    SignInNeeded,
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Whether trying again later can reasonably succeed.
    pub fn transient(&self) -> bool {
        match self {
            Error::Io(_) | Error::Http(_) | Error::Timeout(_) | Error::Tls(_) => true,
            Error::Status { code, .. } => matches!(code, 408 | 425 | 429 | 500 | 502 | 503 | 504 | 509),
            _ => false,
        }
    }

    /// The server is telling us to back off (too many connections or requests).
    pub fn refusal(&self) -> bool {
        matches!(self, Error::Status { code: 429 | 503 | 509, .. })
    }

    /// The link itself may have stopped being valid (signed URLs, sessions).
    pub fn maybe_expired(&self) -> bool {
        matches!(self, Error::Status { code: 401 | 403 | 404 | 410, .. })
    }

    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Error::Status { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

fn integrity_words(expected: &str, actual: &str, whose: Option<&str>) -> String {
    match whose {
        Some(store) => {
            format!("{store} lists another hash for this file: it lists {expected}, the file has {actual}")
        }
        None => format!("the file does not match its checksum: expected {expected}, got {actual}"),
    }
}
