//! A pretend network link: a TCP relay on its own local address that holds every chunk back by a
//! fixed delay and passes at most a fixed number of bytes a second, in order. It can be cut,
//! like pulling the cable: open connections drop and new ones are refused.
//!
//! One ordered delay line for each direction (a task that sends each chunk on its own releases them
//! out of order and gives wrong speeds); the rate is shared by every connection through the link.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;

pub struct Link {
    pub addr: SocketAddr,
    cut: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Link {
    /// Listens on `listen_ip` (port chosen by the system) and relays to `upstream`.
    /// `rate` is bytes a second in the direction from upstream to the client; `None` is unlimited.
    pub async fn start(listen_ip: IpAddr, upstream: SocketAddr, rate: Option<u64>, delay: Duration) -> Link {
        let listener = TcpListener::bind(SocketAddr::new(listen_ip, 0)).await.expect("bind link");
        let addr = listener.local_addr().expect("link address");
        let (cut, cut_rx) = tokio::sync::watch::channel(false);
        let next_free = Arc::new(Mutex::new(Instant::now()));
        let task = tokio::spawn(async move {
            let mut conns = JoinSet::new();
            let mut cut_rx = cut_rx;
            loop {
                tokio::select! {
                    r = listener.accept() => {
                        let Ok((client, _)) = r else { continue };
                        conns.spawn(relay(client, upstream, rate, delay, next_free.clone()));
                    }
                    _ = cut_rx.changed() => { if *cut_rx.borrow() { break } }
                    Some(_) = conns.join_next(), if !conns.is_empty() => {}
                }
            }
            // Dropping the listener and the set refuses new connections and drops open ones.
        });
        Link { addr, cut, task }
    }

    pub fn cut(&self) {
        self.cut.send_replace(true);
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn relay(
    client: TcpStream,
    upstream: SocketAddr,
    rate: Option<u64>,
    delay: Duration,
    next_free: Arc<Mutex<Instant>>,
) {
    let Ok(up) = TcpStream::connect(upstream).await else { return };
    let _ = (client.set_nodelay(true), up.set_nodelay(true));
    let (cr, cw) = client.into_split();
    let (ur, uw) = up.into_split();
    let mut both = JoinSet::new();
    both.spawn(line(cr, uw, None, delay, next_free.clone()));
    both.spawn(line(ur, cw, rate, delay, next_free));
    both.join_next().await;
}

async fn line(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    rate: Option<u64>,
    delay: Duration,
    next_free: Arc<Mutex<Instant>>,
) {
    let (tx, mut rx) = mpsc::channel::<(Instant, Vec<u8>)>(64);
    let reader = tokio::spawn(async move {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let Ok(n) = from.read(&mut buf).await else { return };
            if n == 0 {
                return;
            }
            if tx.send((Instant::now() + delay, buf[..n].to_vec())).await.is_err() {
                return;
            }
        }
    });
    while let Some((ready, chunk)) = rx.recv().await {
        tokio::time::sleep_until(ready).await;
        if let Some(rate) = rate {
            let at = {
                let mut free = next_free.lock().unwrap();
                let start = (*free).max(Instant::now());
                *free = start + Duration::from_secs_f64(chunk.len() as f64 / rate as f64);
                start
            };
            // Timers on Windows tick every 15 ms, which would halve a small chunk's rate; the shared
            // clock keeps count, so only waits worth a timer tick are slept.
            if at > Instant::now() + Duration::from_millis(20) {
                tokio::time::sleep_until(at).await;
            }
        }
        if to.write_all(&chunk).await.is_err() {
            break;
        }
    }
    reader.abort();
}
