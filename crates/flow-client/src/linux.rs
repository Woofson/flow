//! The connection and the window on Linux.

use std::{
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use flow_core::{
    connection::{self, Offer, Session},
    view::{Event, view},
};
use flow_decode::Method;
use flow_platform_linux::now;
pub use flow_platform_linux::private_files::*;
use flow_proto::control::{Capability, Mode};
use tokio::{
    runtime::Runtime,
    sync::{Notify, oneshot},
    time,
};
use winit::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    window::{Window, WindowId},
};

use crate::{
    ConnectArgs, identity, say,
    show::{Arrived, Size, show},
};

/// Frames that arrived but are not decoded yet. More than this means that the graphics
/// chip cannot keep up, and waiting frames would only add delay.
const WAITING: usize = 4;

/// Why the window closes, or `None` if that was the user's wish.
type End = Option<String>;

pub fn connect(args: ConnectArgs) -> Result<(), Box<dyn Error>> {
    let method = args.decoder.as_deref().map(str::parse::<Method>);
    let method = method.transpose()?;
    let number = |n: u32| u16::try_from(n).map_err(|_| "this size is not possible");
    let mode = Mode {
        width: number(args.mode.width())?,
        height: number(args.mode.height())?,
        refresh_hz: number(args.mode.refresh_hz())?,
    };
    let own = identity(args.keys)?;
    let runtime = Runtime::new()?;
    let offer = Offer::new(vec![Capability::HEVC]);
    let session = runtime.block_on(connection::connect(args.host, args.key, &own, &offer));
    let session = session.map_err(|e| format!("{}: {e}", args.host))?;
    say(&format!("connected to {}", args.host));

    let events = EventLoop::<End>::with_user_event().build()?;
    let quit = events.create_proxy();
    ctrlc::set_handler(move || drop(quit.send_event(None)))?;
    if let Some(seconds) = args.seconds {
        let quit = events.create_proxy();
        runtime.spawn(async move {
            time::sleep(Duration::from_secs(seconds)).await;
            let _ = quit.send_event(None);
        });
    }
    let datagrams = session.datagrams.clone();
    let mut app = App {
        title: format!("Remote Flow - {}", args.host),
        mode,
        method,
        quit: events.create_proxy(),
        session: Some(session),
        runtime,
        size: Arc::default(),
        window: None,
        player: None,
        end: None,
    };
    events.run_app(&mut app)?;

    // The host puts its screens back at once if we say goodbye.
    datagrams.close();
    app.runtime
        .block_on(async { time::sleep(Duration::from_millis(100)).await });
    app.runtime.shutdown_timeout(Duration::from_secs(1));
    // The player ends when nothing sends it frames any more. It still uses the window.
    if let Some(player) = app.player
        && player.join().is_err()
    {
        return Err("the part that shows video crashed".into());
    }
    app.end.map_or(Ok(()), |why| Err(why.into()))
}

struct App {
    title: String,
    mode: Mode,
    method: Option<Method>,
    quit: EventLoopProxy<End>,
    session: Option<Session>,
    runtime: Runtime,
    size: Arc<Size>,
    window: Option<Arc<Window>>,
    player: Option<JoinHandle<()>>,
    end: End,
}

impl App {
    fn start(&mut self, events: &ActiveEventLoop) -> Result<(), Box<dyn Error>> {
        let Some(session) = self.session.take() else {
            return Ok(());
        };
        let size = PhysicalSize::new(u32::from(self.mode.width), u32::from(self.mode.height));
        let about = Window::default_attributes()
            .with_title(&self.title)
            .with_inner_size(size);
        let window = Arc::new(events.create_window(about)?);
        self.size.set(window.inner_size().into());
        self.window = Some(window.clone());

        let (frames, waiting) = sync_channel(WAITING);
        let damaged = Arc::new(Notify::new());
        let (ready, started) = oneshot::channel();
        let (size, method) = (self.size.clone(), self.method);
        let (quit, unusable) = (self.quit.clone(), damaged.clone());
        let player = thread::Builder::new().name("player".into());
        self.player = Some(player.spawn(move || {
            if let Err(e) = show(window, &size, method, ready, &waiting, &unusable) {
                let _ = quit.send_event(Some(format!("showing the video: {e}")));
            }
        })?);
        let (mode, quit) = (self.mode, self.quit.clone());
        self.runtime.spawn(async move {
            // Frames that come before the decoder is open would only be thrown away.
            if started.await.is_err() {
                return;
            }
            let mut skipping = false;
            let end = view(session, mode, now, &damaged, |event| {
                receive(event, &frames, &damaged, &mut skipping);
            });
            let _ = quit.send_event(Some(end.await.to_string()));
        });
        Ok(())
    }
}

/// Passes a frame on without ever waiting. After a frame that did not fit, `skipping` is
/// set until the next keyframe, because the frames in between would be decoded wrong.
fn receive(event: Event, frames: &SyncSender<Arrived>, damaged: &Notify, skipping: &mut bool) {
    match event {
        Event::Started { mode, .. } => say(&format!(
            "the host sends {}x{}@{}",
            mode.width, mode.height, mode.refresh_hz
        )),
        Event::Frame { frame, .. } if *skipping && !frame.info.keyframe => {}
        Event::Frame { frame, delay } => {
            let arrived = Arrived {
                data: frame.data,
                keyframe: frame.info.keyframe,
                at: now(),
                delay,
            };
            *skipping = matches!(frames.try_send(arrived), Err(TrySendError::Full(_)));
            if *skipping {
                damaged.notify_one();
            }
        }
    }
}

impl ApplicationHandler<End> for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if let Err(e) = self.start(events) {
            self.end = Some(e.to_string());
            events.exit();
        }
    }

    fn user_event(&mut self, events: &ActiveEventLoop, end: End) {
        self.end = end;
        events.exit();
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => events.exit(),
            WindowEvent::Resized(size) => self.size.set(size.into()),
            _ => {}
        }
    }
}

impl Size {
    pub fn set(&self, (width, height): (u32, u32)) {
        let both = u64::from(width) << 32 | u64::from(height);
        self.0.store(both, Ordering::Relaxed);
    }

    pub fn get(&self) -> (u32, u32) {
        let both = self.0.load(Ordering::Relaxed);
        ((both >> 32) as u32, both as u32)
    }
}

impl Default for Size {
    fn default() -> Self {
        Self(AtomicU64::new(0))
    }
}

#[cfg(test)]
mod tests {
    use flow_proto::{
        assemble::Frame,
        video::{FrameInfo, Profile},
    };

    use super::*;

    #[test]
    fn after_a_frame_that_did_not_fit_only_a_keyframe_is_passed_on() {
        let (frames, waiting) = sync_channel(1);
        let damaged = Notify::new();
        let mut skipping = false;
        let mut arrive = |number: u32, keyframe| {
            let info = FrameInfo {
                stream: 1,
                number,
                keyframe,
                profile: Profile::Game,
                captured: 0,
            };
            let frame = Frame {
                info,
                data: vec![number as u8],
                lost_before: 0,
            };
            let event = Event::Frame { frame, delay: None };
            receive(event, &frames, &damaged, &mut skipping);
        };
        let next = || waiting.try_recv().ok().map(|frame| frame.data[0]);

        arrive(1, true);
        arrive(2, false); // There is no room for this one.
        assert_eq!(next(), Some(1));
        arrive(3, false); // There is room, but this one needs number 2.
        assert_eq!(next(), None);
        arrive(4, true);
        arrive(5, true); // No room for a keyframe either.
        assert_eq!(next(), Some(4));
        arrive(6, false);
        assert_eq!(next(), None);
        arrive(7, true);
        assert_eq!(next(), Some(7));
        arrive(8, false);
        assert_eq!(next(), Some(8));
    }
}
