//! A simulated network for tests.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::{net::UdpSocket, time};

const LOCAL: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

pub struct Network {
    /// Where the client connects to.
    pub address: SocketAddr,
    /// Loses everything while this is true.
    #[allow(dead_code, reason = "not every test uses it")]
    pub down: Arc<AtomicBool>,
}

/// A network between host and client that loses 2% of the packets, doubles 1%, and
/// delays each by 5 ms and some by up to 4 ms more, which changes their order. Packets
/// queue up if more than `rate` bytes per second come, and are lost after 100 ms.
pub async fn bad_network(host: SocketAddr, rate: f64) -> Network {
    let outside = Arc::new(UdpSocket::bind(LOCAL).await.unwrap());
    let inside = Arc::new(UdpSocket::bind(LOCAL).await.unwrap());
    let address = outside.local_addr().unwrap();
    let client = Arc::new(Mutex::new(None));
    let down = Arc::new(AtomicBool::new(false));
    for to_host in [true, false] {
        let (from, to) = if to_host {
            (&outside, &inside)
        } else {
            (&inside, &outside)
        };
        let (from, to, client) = (from.clone(), to.clone(), client.clone());
        let down = down.clone();
        tokio::spawn(async move {
            let mut random = 0x9e37_79b9_7f4a_7c15_u64;
            let mut free = time::Instant::now();
            let mut data = [0; 2000];
            while let Ok((len, sender)) = from.recv_from(&mut data).await {
                if to_host {
                    *client.lock().unwrap() = Some(sender);
                }
                let target = if to_host {
                    Some(host)
                } else {
                    *client.lock().unwrap()
                };
                let target = target.expect("the client speaks first");
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                let copies = match (random >> 20) % 100 {
                    0 | 1 => 0,
                    2 => 2,
                    _ => 1,
                };
                let extra = if (random >> 40).is_multiple_of(16) {
                    (random >> 50) % 4000
                } else {
                    0
                };
                let now = time::Instant::now();
                if down.load(Ordering::Relaxed) || free > now + Duration::from_millis(100) {
                    continue;
                }
                free = free.max(now) + Duration::from_secs_f64(len as f64 / rate);
                for _ in 0..copies {
                    let (to, data) = (to.clone(), data[..len].to_vec());
                    tokio::spawn(async move {
                        time::sleep_until(free + Duration::from_micros(5000 + extra)).await;
                        let _ = to.send_to(&data, target).await;
                    });
                }
            }
        });
    }
    Network { address, down }
}
