//! The Confluo download engine.

pub mod awake;
pub mod disk;
pub mod dns;
pub mod download;
pub mod error;
#[doc(hidden)]
pub mod fuzz_proof;
#[doc(hidden)]
pub mod fuzzing;
pub mod hand;
pub mod hash;
pub mod http;
pub mod journal;
pub mod kind;
mod kind_net;
pub mod limit;
pub mod link;
pub mod lookalike;
pub mod manager;
pub mod mismatch;
pub mod name;
pub mod probe;
pub mod proof;
pub mod proxy;
pub mod ranges;
pub mod routes;
pub mod sched;
pub mod secret;
pub mod tls;
pub mod tuner;

pub use download::{Command, Config, Outcome, Phase, Route, Snapshot, Spec, Verdict, download};
pub use error::{Error, Result};
pub use hash::Checksum;
