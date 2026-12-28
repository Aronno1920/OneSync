//! A line with a certain length and bandwidth between two programs on one computer, for TCP and
//! UDP. It makes transfers comparable that would otherwise depend on the state of a network.
//!
//! What it cannot show: TCP connections end here and begin again, so that they never lose
//! anything and never have to find out how fast the line is. UDP packets are dropped when they
//! would have to wait too long, as in a router. That is an advantage for everything on TCP.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Packets that would have to wait longer than this for their turn are dropped.
const LONGEST_QUEUE: Duration = Duration::from_millis(50);

/// One direction. Everything that is under way there shares its bandwidth.
struct Lane {
    delay: Duration,
    /// Nothing if there is no limit.
    bytes_per_second: Option<f64>,
    free: Mutex<Instant>,
}

impl Lane {
    /// When something that is sent now arrives. `None` if it has to wait too long.
    fn arrival(&self, bytes: usize, may_drop: bool) -> Option<Instant> {
        let now = Instant::now();
        let Some(rate) = self.bytes_per_second else { return Some(now + self.delay) };
        let mut free = self.free.lock().unwrap();
        let begin = (*free).max(now);
        if may_drop && begin - now > LONGEST_QUEUE {
            return None;
        }
        *free = begin + Duration::from_secs_f64(bytes as f64 / rate);
        Some(*free + self.delay)
    }
}

fn wait_until(t: Instant) {
    let left = t.saturating_duration_since(Instant::now());
    if !left.is_zero() {
        std::thread::sleep(left);
    }
}

/// Runs until the program ends. `delay` is the time for one direction.
pub fn run(listen: &str, target: &str, delay: Duration, megabits: Option<f64>) -> io::Result<()> {
    let lane = || Arc::new(Lane { delay, bytes_per_second: megabits.map(|m| m * 1e6 / 8.0), free: Mutex::new(Instant::now()) });
    let (there, back) = (lane(), lane());
    let to: SocketAddr = target.parse().map_err(io::Error::other)?;
    let tcp = TcpListener::bind(listen)?;
    let udp = Arc::new(UdpSocket::bind(tcp.local_addr()?)?);
    big(&udp);
    println!("ready on {}", tcp.local_addr()?);
    let lanes = (there.clone(), back.clone());
    std::thread::spawn(move || {
        for from in tcp.incoming().flatten() {
            let Ok(to) = TcpStream::connect(to) else { continue };
            for (a, b, lane) in [(&from, &to, &lanes.0), (&to, &from, &lanes.1)] {
                let (Ok(a), Ok(b)) = (a.try_clone(), b.try_clone()) else { continue };
                let _ = (a.set_nodelay(true), b.set_nodelay(true));
                stream(a, b, lane.clone());
            }
        }
    });
    let mut flows: HashMap<SocketAddr, std::sync::mpsc::SyncSender<(Instant, Vec<u8>)>> = HashMap::new();
    let mut buf = vec![0; 65_536];
    loop {
        // Windows reports here that an earlier packet did not arrive.
        let Ok((n, from)) = udp.recv_from(&mut buf) else { continue };
        let Some(at) = there.arrival(n, true) else { continue };
        let flow = flows.entry(from).or_insert_with(|| {
            let (tx, rx) = sync_channel(100_000);
            let s = Arc::new(UdpSocket::bind("127.0.0.1:0").and_then(|s| s.connect(to).map(|_| s)).expect("a free port"));
            big(&s);
            let send = s.clone();
            packets(rx, move |p| drop(send.send(p)));
            let (udp, back) = (udp.clone(), back.clone());
            let (tx2, rx2) = sync_channel(100_000);
            packets(rx2, move |p| drop(udp.send_to(p, from)));
            std::thread::spawn(move || {
                let mut buf = vec![0; 65_536];
                loop {
                    let Ok(n) = s.recv(&mut buf) else { continue };
                    if let Some(at) = back.arrival(n, true) {
                        let _ = tx2.send((at, buf[..n].to_vec()));
                    }
                }
            });
            tx
        });
        let _ = flow.send((at, buf[..n].to_vec()));
    }
}

fn big(s: &UdpSocket) {
    let s = socket2::SockRef::from(s);
    let _ = (s.set_recv_buffer_size(8 << 20), s.set_send_buffer_size(8 << 20));
}

fn packets(from: Receiver<(Instant, Vec<u8>)>, send: impl Fn(&[u8]) + Send + 'static) {
    std::thread::spawn(move || {
        for (at, p) in from {
            wait_until(at);
            send(&p);
        }
    });
}

fn stream(mut from: TcpStream, mut to: TcpStream, lane: Arc<Lane>) {
    // At most 64 MB under way, which is more than any line here can hold.
    let (tx, rx) = sync_channel::<(Instant, Vec<u8>)>(1024);
    std::thread::spawn(move || {
        let mut buf = vec![0; 65_536];
        while let Ok(n) = from.read(&mut buf) {
            let at = lane.arrival(n, false).expect("nothing is dropped");
            if n == 0 || tx.send((at, buf[..n].to_vec())).is_err() {
                break;
            }
        }
    });
    std::thread::spawn(move || {
        for (at, data) in rx {
            wait_until(at);
            if to.write_all(&data).is_err() {
                break;
            }
        }
        let _ = to.shutdown(Shutdown::Write);
    });
}
