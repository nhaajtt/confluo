//! Review: a receiver that goes silent without closing its connection.

use std::net::IpAddr;
use std::time::Duration;

use super::receive::dial;
use super::{Decision, ReceiveOptions, SendConfig, crypto, offer, receive};

/// The first receiver proved the secret and then its PC went away without a goodbye (power,
/// crash, Wi-Fi lost): the sender gets no end of stream. The person tries again with the same
/// code. The claim of the dead receiver must not shut the live one out for the whole life of
/// the code (15 minutes): the sender waits for the answer to its offer with no time limit and
/// its accepted sockets carry no keep-alive.
#[tokio::test]
async fn review_a_receiver_that_went_silent_blocks_the_same_person_trying_again() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let path = src.path().join("a.bin");
    std::fs::write(&path, vec![7u8; 3 << 20]).unwrap();
    let o = offer(&path, SendConfig::new(vec!["127.0.0.1".parse::<IpAddr>().unwrap()])).await.unwrap();
    let cfg = crypto::client_config().unwrap();
    let pair = super::receive::Pair { via: super::Via::Default, addr: o.code().addrs()[0] };
    // The silent one: proven, claim held, never reads the offer, never closes.
    let silent = dial(&pair, o.code(), &cfg, None).await.ok().unwrap();
    // The same person again, a moment later.
    let opts = ReceiveOptions::new(dst.path().to_path_buf());
    let got = tokio::time::timeout(
        Duration::from_secs(20),
        receive(o.code(), opts, |_| async { Decision::Accept }),
    )
    .await;
    drop(silent);
    assert!(matches!(got, Ok(Ok(_))), "the second try was shut out: {got:?}");
}

/// A stranger who does not hold the secret cannot take anything over: the receiver that proved it
/// and is still being asked goes on, and gets its file.
#[tokio::test]
async fn a_stranger_without_the_proof_takes_nothing_over() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let path = src.path().join("a.bin");
    std::fs::write(&path, vec![5u8; 2 << 20]).unwrap();
    let o = offer(&path, SendConfig::new(vec!["127.0.0.1".parse::<IpAddr>().unwrap()])).await.unwrap();
    let code = o.code().clone();
    let opts = ReceiveOptions::new(dst.path().to_path_buf());
    let real = tokio::spawn(async move {
        receive(&code, opts, |_| async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            Decision::Accept
        })
        .await
    });
    // Wait until the sender shows the claim, then a stranger tries every way a stranger can.
    for _ in 0..100 {
        if matches!(o.state(), super::State::Claimed { .. }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(matches!(o.state(), super::State::Claimed { .. }), "the receiver never claimed");
    let cfg = crypto::client_config().unwrap();
    let wrong = super::Code::new([9u8; 16], o.code().addrs().to_vec()).unwrap();
    let pair = super::receive::Pair { via: super::Via::Default, addr: o.code().addrs()[0] };
    assert!(dial(&pair, &wrong, &cfg, None).await.is_err(), "a stranger got through the gate");
    assert!(dial(&pair, &wrong, &cfg, Some([1u8; 32])).await.is_err());
    assert!(matches!(o.state(), super::State::Claimed { .. }), "the claim changed: {:?}", o.state());
    let got = tokio::time::timeout(Duration::from_secs(20), real).await;
    assert!(matches!(got, Ok(Ok(Ok(_)))), "the receiver that was first lost its file: {got:?}");
}
