//! Streams from a real Hyprland desktop to a client in this test,
//! over a simulated network that loses 2% of the packets:
//!
//!     cargo test --release -p flow-host --test live_stream -- --ignored --nocapture
#![cfg(target_os = "linux")]

use std::{
    io::{BufRead, BufReader, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    connection::{Error, Offer, connect},
    identity::{Fingerprint, Identity},
    stats::Times,
    view::{Event, Wishes, view},
};
use flow_platform_linux::{hyprland::Hyprland, now};
use flow_proto::control::{Capability, Mode};
use tokio::{task::JoinHandle, time};

mod desktop;
#[path = "../../flow-core/tests/network/mod.rs"]
mod network;

use desktop::{has_flow_display, places, signal, wait_until_gone};
use network::{Network, bad_network};

const HOST: &str = env!("CARGO_BIN_EXE_remote-host");
const MODE: Mode = Mode {
    width: 1920,
    height: 1080,
    refresh_hz: 120,
};
const FAST: f64 = 1e9;

struct Running {
    child: Child,
    address: SocketAddr,
    key: Fingerprint,
    settings: PathBuf,
}

impl Running {
    /// Starts `remote-host serve` with its own settings, and lets `client` in.
    fn start(name: &str, client: &Identity, more: &[&str]) -> Self {
        let settings = format!("flow-stream-{name}-{}", std::process::id());
        let settings = std::env::temp_dir().join(settings);
        let folder = ["--settings", settings.to_str().unwrap()];
        let run = |args: &[&str]| {
            let command = Command::new(HOST).args(args).args(folder).output();
            let output = command.unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        let key = run(&["key"]).parse().unwrap();
        run(&["approve", &client.fingerprint().to_string(), "test"]);
        let mut child = Command::new(HOST)
            .args(["serve", "--listen", "127.0.0.1:0"])
            .args(folder)
            .args(more)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let address = lines
            .by_ref()
            .find_map(|l| Some(l.unwrap().split_once("listening on ")?.1.parse().unwrap()));
        // Shows the rest, and keeps the pipe open.
        thread::spawn(move || lines.for_each(|l| println!("  {}", l.unwrap_or_default())));
        Self {
            child,
            address: address.expect("the host ended early"),
            key,
            settings,
        }
    }

    fn stop(mut self) {
        signal(self.child.id(), "-INT");
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.settings);
    }
}

#[derive(Default)]
struct Seen {
    video: Vec<u8>,
    frames: usize,
    keyframes: usize,
    arrived: Vec<Duration>,
    delays: Times,
}

type Client = (JoinHandle<Error>, Arc<Mutex<Seen>>, Arc<AtomicBool>);

/// Connects a client through a bad network. With `lose_start`, the network fails when the
/// host says that video follows, and works again after 300 ms.
async fn client(host: &Running, identity: &Identity, lose_start: bool) -> Client {
    let Network { address, down } = bad_network(host.address, FAST).await;
    let offer = Offer::new(vec![Capability::HEVC]);
    let session = connect(address, host.key, identity, &offer).await.unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let task = tokio::spawn({
        let (seen, down) = (seen.clone(), down.clone());
        async move {
            view(
                session,
                MODE,
                now,
                &Wishes::default(),
                |event| match event {
                    Event::Started { codec, mode } => {
                        assert_eq!((codec, mode), (Capability::HEVC, MODE));
                        if lose_start {
                            down.store(true, Ordering::Relaxed);
                            let down = down.clone();
                            tokio::spawn(async move {
                                time::sleep(Duration::from_millis(300)).await;
                                down.store(false, Ordering::Relaxed);
                            });
                        }
                    }
                    Event::Trouble(_)
                    | Event::Name(_)
                    | Event::System(_)
                    | Event::Numbers(_)
                    | Event::Rate(_)
                    | Event::Pointer(_)
                    | Event::Held(_)
                    | Event::Covered(_)
                    | Event::Sound(..) => {}
                    Event::Frame { frame, delay } => {
                        let mut seen = seen.lock().unwrap();
                        seen.video.extend(&frame.data);
                        seen.frames += 1;
                        seen.keyframes += usize::from(frame.info.keyframe);
                        seen.arrived.push(now());
                        if let Some(delay) = delay {
                            seen.delays.add(delay);
                        }
                    }
                },
            )
            .await
        }
    });
    (task, seen, down)
}

/// Decodes the video, which fails if a frame refers to one that is missing.
fn decode(video: &[u8], folder: &Path) -> usize {
    let path = folder.join("seen.h265");
    std::fs::File::create(&path)
        .unwrap()
        .write_all(video)
        .unwrap();
    let output = Command::new("ffprobe")
        .args(["-v", "warning", "-count_frames", "-show_entries"])
        .args(["stream=nb_read_frames", "-of", "csv=p=0"])
        .arg(&path)
        .output()
        .unwrap();
    let complaints = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && complaints.is_empty(),
        "{complaints}"
    );
    let count = String::from_utf8(output.stdout).unwrap();
    count.trim().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a live Hyprland desktop and a card that encodes"]
async fn a_client_sees_the_desktop() {
    let hyprland = Hyprland::from_env().unwrap();
    assert!(!has_flow_display(&hyprland));
    let before = places(&hyprland);
    let (identity, stranger) = [(); 2].map(|()| Identity::generate().unwrap().0).into();

    println!("a moving picture, with an interruption of 0.3 s");
    let host = Running::start("moving", &identity, &["--test-picture"]);
    let offer = Offer::new(vec![Capability::HEVC]);
    let refused = connect(host.address, host.key, &stranger, &offer).await;
    assert!(matches!(refused, Err(Error::NotApproved)));
    assert!(!has_flow_display(&hyprland));
    let (task, seen, down) = client(&host, &identity, false).await;
    time::sleep(Duration::from_secs(5)).await;
    down.store(true, Ordering::Relaxed);
    time::sleep(Duration::from_millis(300)).await;
    down.store(false, Ordering::Relaxed);
    let up = now();
    time::sleep(Duration::from_secs(5)).await;
    assert!(has_flow_display(&hyprland));
    // As if someone pulled the cable: the client cannot even say goodbye.
    down.store(true, Ordering::Relaxed);
    task.abort();
    let _ = task.await;
    let start = Instant::now();
    while has_flow_display(&hyprland) {
        assert!(start.elapsed() < Duration::from_secs(8));
        time::sleep(Duration::from_millis(50)).await;
    }
    println!(
        "the display was gone {:?} after the client",
        start.elapsed()
    );
    time::sleep(Duration::from_millis(300)).await;
    assert_eq!(places(&hyprland), before);
    let first = std::mem::take(&mut *seen.lock().unwrap());
    let back = first.arrived.iter().find(|t| **t > up).unwrap();
    println!(
        "{} frames, {} of them keyframes, back {:?} after the interruption; shown to arrived: {}",
        first.frames,
        first.keyframes,
        *back - up,
        first.delays.summary().unwrap()
    );
    assert_eq!(decode(&first.video, &host.settings), first.frames);
    assert!(first.frames > 1000 && *back - up < Duration::from_secs(1));

    println!("the same client again, and a second one meanwhile");
    let (task, seen, _) = client(&host, &identity, false).await;
    time::sleep(Duration::from_secs(1)).await;
    let id = stranger.fingerprint().to_string();
    let folder = host.settings.to_str().unwrap();
    let approve = Command::new(HOST)
        .args(["approve", &id, "--settings", folder])
        .status();
    assert!(approve.unwrap().success());
    let session = connect(host.address, host.key, &stranger, &offer).await;
    let unused = Wishes::default();
    let second = view(session.unwrap(), MODE, now, &unused, |_| {
        panic!("no video for this one")
    });
    assert!(matches!(second.await, Error::Refused(why) if why.contains("another computer")));
    host.stop();
    assert!(matches!(task.await.unwrap(), Error::Refused(why) if why == "the host stopped"));
    assert!(seen.lock().unwrap().frames > 60);
    assert!(!has_flow_display(&hyprland));

    println!("a still picture, whose first frame is lost");
    let host = Running::start("still", &identity, &[]);
    let (task, seen, _) = client(&host, &identity, true).await;
    time::sleep(Duration::from_secs(3)).await;
    let still = std::mem::take(&mut *seen.lock().unwrap());
    println!("{} frames arrived", still.frames);
    assert!(still.frames > 0);
    assert_eq!(decode(&still.video, &host.settings), still.frames);
    task.abort();
    host.stop();

    println!("a killed host");
    let mut host = Running::start("killed", &identity, &["--test-picture"]);
    let (task, seen, _) = client(&host, &identity, false).await;
    time::sleep(Duration::from_secs(1)).await;
    assert!(seen.lock().unwrap().frames > 0);
    signal(host.child.id(), "-KILL");
    host.child.wait().unwrap();
    println!(
        "the display was gone after {:?}",
        wait_until_gone(&hyprland)
    );
    let end = task.await.unwrap();
    // Its network part is a program of its own, which can still say so.
    assert!(
        matches!(&end, Error::Refused(why) if why == "the host has stopped"),
        "{end:?}"
    );
    assert_eq!(places(&hyprland), before);
}
