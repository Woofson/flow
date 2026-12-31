//! The thread that decodes frames and shows the newest one.

use std::{
    error::Error,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::Duration,
};

use flow_core::{key_test, stats::Times, view::Wishes};
use flow_decode::{Artist, Fed, Feeder, Notice, Pane, Picture, Player, Scene, Tone, Wish};
use tokio::sync::oneshot;

use crate::{
    board::Board,
    hold::Hold,
    key_test::KeyTest,
    load::{Load, Step},
    meter::{Meter, Shown},
    say,
    system::{now, refreshes},
};

/// How often to look for a new size of the window or new messages while no video comes.
const LOOK: Duration = Duration::from_millis(25);
/// How often the numbers in the overlay change. Faster is hard to read.
const REFRESH: Duration = Duration::from_millis(500);
/// The same while a message moves.
const LOOK_CLOSER: Duration = Duration::from_millis(8);

/// A frame as it came from the network.
pub struct Arrived {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub at: Duration,
    /// From being shown on the host until `at`.
    pub delay: Option<Duration>,
}

/// Frames that arrived but are not decoded yet. More than this means that the decoder
/// cannot keep up, and waiting frames would only add delay.
const WAITING: usize = 4;
/// More frames than can come while the desktop holds us up.
pub const MOST: usize = 128;
/// Drawing never takes this long, unless the desktop does not take the picture. Some
/// desktops do that while the window cannot be seen.
const HELD_UP: Duration = Duration::from_millis(30);

/// Decides whether another frame may wait. The thread that receives asks, and the one
/// that decodes says how it is doing.
#[derive(Default)]
pub struct Pace {
    waiting: AtomicUsize,
    /// Until this time, in microseconds, more frames may wait: during a drawing, and
    /// afterwards while the decoder catches up.
    until: AtomicU64,
}

impl Pace {
    pub fn has_room(&self, now: Duration) -> bool {
        let held_up = (now.as_micros() as u64) < self.until.load(Ordering::Relaxed);
        self.waiting.load(Ordering::Relaxed) < if held_up { MOST } else { WAITING }
    }

    /// Call this before the frame is sent, so that it is never taken before it is counted.
    pub fn arrived(&self) {
        self.waiting.fetch_add(1, Ordering::Relaxed);
    }

    /// Has to follow `arrived`, once for each frame.
    pub fn taken(&self) {
        self.waiting.fetch_sub(1, Ordering::Relaxed);
    }

    fn draws(&self) {
        self.until.store(u64::MAX, Ordering::Relaxed);
    }

    fn has_drawn(&self, start: Duration, end: Duration) {
        let took = end.saturating_sub(start);
        // Catching up may take as long as the frames were held up.
        let until = if took < HELD_UP { end } else { end + took };
        self.until
            .store(until.as_micros() as u64, Ordering::Relaxed);
    }
}

/// `first` and the frames that wait behind it now. Those that come meanwhile are for the
/// next time: a slow decoder would never get to the end of them, and show nothing.
fn waiting_now(
    first: Arrived,
    frames: &Receiver<Arrived>,
    pace: &Pace,
) -> impl Iterator<Item = Arrived> {
    // `first` is still counted.
    let behind = pace.waiting.load(Ordering::Relaxed).saturating_sub(1);
    std::iter::once(first).chain(frames.try_iter().take(behind))
}

/// The size of the window.
pub struct Size {
    /// Width and height in one number, so that they always match.
    pub both: AtomicU64,
    /// How large the desktop wants things to be, as the bits of an `f32`.
    pub scale: AtomicU32,
}

#[derive(Default)]
struct Report {
    frames: u64,
    shown: u64,
    replaced: u64,
    /// Never drawn, because the screen shows fewer pictures than there are.
    surplus: u64,
    hidden: u64,
    errors: u64,
    network: Times,
    decode: Times,
    draw: Times,
    here: Times,
    total: Times,
}

/// What the thread that shows video has in common with the others.
pub struct Shared<'a> {
    pub size: &'a Size,
    pub wishes: &'a Wishes,
    pub board: &'a Board,
    pub pace: &'a Pace,
    pub meter: &'a Meter,
    pub load: &'a Load,
    pub key_test: Option<&'a KeyTest>,
}

/// Runs until no more frames can come. Says on `ready` when it can take the first one.
pub fn show(
    pane: Pane,
    wish: Wish,
    ready: oneshot::Sender<()>,
    frames: Receiver<Arrived>,
    shared: &Shared,
) -> Result<(), Box<dyn Error>> {
    let artist = Artist::new()?;
    let scene = &Mutex::default();
    let (going, stopped) = mpsc::channel();
    thread::scope(|threads| {
        threads.spawn(move || paint(artist, &stopped, shared, scene));
        // Dropped at the end, also after an error, which stops the other thread.
        let _going = going;
        play(pane, wish, ready, frames, shared, scene)
    })
}

/// Paints what lies on top of the video, so that the video never waits for it. Runs until
/// the other side of `stopped` is gone.
fn paint(mut artist: Artist, stopped: &Receiver<()>, shared: &Shared, scene: &Mutex<Arc<Scene>>) {
    let mut before = None;
    let mut wait = Duration::ZERO;
    let mut stats = None;
    let mut turn = None;
    while stopped.recv_timeout(wait) == Err(RecvTimeoutError::Timeout) {
        let Shared {
            size, board, meter, ..
        } = shared;
        let time = now();
        let new_turn = Some((time.as_millis() / REFRESH.as_millis(), meter.size()));
        if turn != new_turn {
            turn = new_turn;
            stats = meter.stats(time);
        }
        let notice = board.notice(time);
        let notice = Notice {
            // They would be about something that is over.
            stats: stats.clone().filter(|_| !notice.logo),
            ..notice
        };
        let light = flow_draw::theme::is_light();
        let now = (notice, size.get(), size.scale(), light);
        if before.as_ref() == Some(&now) {
            wait = LOOK;
            continue;
        }
        before = Some(now.clone());
        let new = Arc::new(artist.paint(now.0, now.1, now.2));
        wait = if new.is_moving() { LOOK_CLOSER } else { LOOK };
        *scene.lock().unwrap_or_else(PoisonError::into_inner) = new;
    }
}

fn play(
    pane: Pane,
    wish: Wish,
    ready: oneshot::Sender<()>,
    frames: Receiver<Arrived>,
    shared: &Shared,
    scene: &Mutex<Arc<Scene>>,
) -> Result<(), Box<dyn Error>> {
    let at = shared.size.get();
    let mut player = Player::new(pane, at, wish)?;
    if shared.key_test.is_some() {
        player.watch(key_test::MIDDLE);
    }
    say(&format!(
        "decoding on {} with {}",
        player.chip(),
        player.method()
    ));
    shared.meter.decodes_with(player.method());
    shared.meter.has_chip(player.chip());
    if let Wish::Rather(method) = wish
        && method != player.method()
    {
        say(&format!("{method} does not work on this computer"));
        let text = "This computer cannot decode the video as chosen, so it does it as usual";
        shared.board.say(Tone::Warning, text, now());
    }
    let feeder = player.feeder()?;
    let mut stage = Stage {
        player,
        shared,
        scene,
        above: Arc::default(),
        at,
        resized: None,
        due: false,
        last: None,
        busy_until: Duration::ZERO,
        report: Report::default(),
    };
    let _ = ready.send(());
    let left = match feeder {
        Some(feeder) => overlapping(&mut stage, feeder, frames)?,
        None => Some((None, frames)),
    };
    if let Some((first, frames)) = left {
        in_turn(&mut stage, first, &frames)?;
    }
    stage.report.print();
    let busy = shared.load.percent();
    say(&format!("busy at the end: {busy}% of the time"));
    Ok(())
}

/// When the parts of the way of one picture began.
struct Way {
    arrived: Duration,
    /// The decoder got it.
    begin: Duration,
    decoded: Duration,
    network: Option<Duration>,
}

/// The window, with what is in it now.
struct Stage<'a> {
    /// Kept to draw it again when the window changes its size. Gone before the player.
    last: Option<Picture>,
    player: Player,
    shared: &'a Shared<'a>,
    /// What should lie on top, and what does.
    scene: &'a Mutex<Arc<Scene>>,
    above: Arc<Scene>,
    /// The size of the window.
    at: (u32, u32),
    /// When it changed, until `has_settled`.
    resized: Option<Duration>,
    /// Something changed that is not on the screen yet.
    due: bool,
    /// Until then, the time counts as busy already.
    busy_until: Duration,
    report: Report,
}

impl Stage<'_> {
    /// How long to wait for a picture before something else may have to be drawn.
    fn patience(&self) -> Duration {
        if self.above.is_moving() {
            LOOK_CLOSER
        } else {
            LOOK
        }
    }

    fn look_for_changes(&mut self) -> Result<(), Box<dyn Error>> {
        let scene = self.scene;
        // Let go of at once, because the other thread must not wait for the drawing.
        let newest = scene.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if !Arc::ptr_eq(&self.above, &newest) {
            self.above = newest;
            self.due = true;
            self.player.lay_over(&self.above)?;
        }
        if self.shared.board.is_empty() && self.last.take().is_some() {
            self.due = true;
        }
        let size = self.shared.size.get();
        if self.at != size {
            self.at = size;
            self.resized = Some(now());
            self.due = true;
        }
        Ok(())
    }

    /// Says once that the window has kept a new size for a while.
    fn has_settled(&mut self) -> bool {
        let settled = |at: &mut Duration| now().saturating_sub(*at) > SETTLED;
        self.resized.take_if(settled).is_some()
    }

    /// Draws the last picture again if something around it has changed.
    fn draw_again(&mut self) -> Result<(), Box<dyn Error>> {
        if !self.due {
            return Ok(());
        }
        // The desktop can hold us up here too, for example with the overlay on top of a
        // picture that stands still.
        let start = now();
        self.shared.pace.draws();
        self.due = !match &self.last {
            Some(picture) => self.player.show(picture, self.at)?,
            None => self.player.clear(self.at)?,
        };
        self.shared.pace.has_drawn(start, now());
        Ok(())
    }

    /// A newer picture is there already.
    fn replaced(&mut self) {
        self.report.replaced += 1;
        self.shared.load.late();
        self.shared.meter.skipped();
    }

    /// Counts the time since `begin` as busy, up to now.
    fn has_decoded(&mut self, begin: Duration) {
        let end = now();
        let begin = begin.max(self.busy_until);
        self.shared.load.worked(begin, end, end);
        self.busy_until = end;
    }

    fn draw(&mut self, picture: Picture, times: &Way) -> Result<(), Box<dyn Error>> {
        let Shared {
            pace,
            meter,
            load,
            key_test,
            ..
        } = self.shared;
        if self.shared.board.is_empty() {
            // The connection is over.
            return Ok(());
        }
        let start = now();
        pace.draws();
        let shown = self.player.show(&picture, self.at)?;
        let end = now();
        pace.has_drawn(start, end);
        load.worked(times.begin.max(self.busy_until), start, end);
        self.busy_until = end;
        self.last = Some(picture);
        if !shown {
            // Not counted as skipped: usually the window is minimised, and nobody misses
            // a picture.
            self.report.hidden += 1;
            load.held_up();
            return Ok(());
        }
        self.due = false;
        // On the graphics chip, decoding can go on during the drawing.
        let decoded = self.player.decoded().map_or(times.decoded, |at| {
            end.saturating_sub(at.elapsed()).max(times.decoded)
        });
        let shown = Shown {
            network: times.network,
            decode: decoded.saturating_sub(times.arrived),
            show: end.saturating_sub(decoded),
        };
        meter.shown(shown, end);
        let report = &mut self.report;
        report.shown += 1;
        report.decode.add(shown.decode);
        report.draw.add(shown.show);
        let here = end.saturating_sub(times.arrived);
        report.here.add(here);
        if let (Some(test), Some(brightness)) = (key_test, self.player.watched()) {
            test.drawn(brightness, end, times.network.map(|network| network + here));
        }
        if let Some(network) = times.network {
            report.total.add(network + here);
        }
        Ok(())
    }
}

/// A picture that waits for the refresh of the screen, or for a newer one.
struct Held {
    picture: Picture,
    times: Way,
    until: Duration,
    /// How long it took to decode.
    decoding: Duration,
}

/// A wait ends up to this much later than asked for.
const INEXACT: Duration = Duration::from_millis(2);

/// The next frame, if one comes before `until`.
fn next_before(
    until: Duration,
    frames: &Receiver<Arrived>,
) -> Result<Option<Arrived>, Disconnected> {
    loop {
        let left = until.saturating_sub(now());
        if left.is_zero() {
            return Ok(None);
        }
        let wait = left.saturating_sub(INEXACT);
        if wait.is_zero() {
            thread::yield_now();
        }
        match frames.recv_timeout(wait) {
            Ok(frame) => return Ok(Some(frame)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(Disconnected),
        }
    }
}

/// Once the window has kept its size for this long, nobody is changing it any more.
const SETTLED: Duration = Duration::from_millis(200);

/// No more frames can come.
struct Disconnected;

/// Decodes and draws one after the other, until no more frames can come. `first` was
/// taken from `frames` before.
fn in_turn(
    stage: &mut Stage,
    mut first: Option<Arrived>,
    frames: &Receiver<Arrived>,
) -> Result<(), Box<dyn Error>> {
    let Shared {
        wishes,
        board,
        pace,
        meter,
        load,
        ..
    } = stage.shared;
    load.overlaps(false);
    let mut method = stage.player.method();
    // After an error, only a keyframe can be decoded.
    let mut broken = false;
    let lead = stage.player.lead()?;
    let clock = lead.and(stage.player.window()).and_then(refreshes);
    let mut hold = lead.map(Hold::new);
    let next_turn = |hold: &mut Option<Hold>| {
        let now = now();
        hold.as_mut()?
            .until(now, load.rate(), clock.as_ref()?(now)?)
    };
    let mut held: Option<Held> = None;
    loop {
        keep_up(load, wishes, board);
        let first = match (first.take(), &held) {
            (Some(frame), _) => Some(frame),
            (None, Some(waiting)) => match next_before(waiting.until, frames) {
                Ok(Some(frame)) => Some(frame),
                Ok(None) => {
                    if let Some(mut waiting) = held.take() {
                        stage.look_for_changes()?;
                        // The wait was not work.
                        let begin = now();
                        waiting.times.begin = begin;
                        stage.draw(waiting.picture, &waiting.times)?;
                        if let Some(hold) = &mut hold {
                            let end = now();
                            hold.drawn(waiting.decoding + end.saturating_sub(begin), end);
                        }
                    }
                    continue;
                }
                Err(Disconnected) => return Ok(()),
            },
            (None, None) => match frames.recv_timeout(stage.patience()) {
                Ok(frame) => Some(frame),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            },
        };
        stage.look_for_changes()?;
        if stage.has_settled()
            && let Some(hold) = &mut hold
        {
            hold.may_have_queued();
        }
        let Some(first) = first else {
            // This would queue too, for example while the overlay moves.
            let queues = stage.due && hold.as_ref().is_some_and(Hold::queues);
            let until = queues.then(|| next_turn(&mut hold)).flatten();
            let begin = until.unwrap_or_default().max(now());
            thread::sleep(begin.saturating_sub(now()));
            stage.draw_again()?;
            if let Some(hold) = hold.as_mut().filter(|_| queues) {
                let end = now();
                hold.drawn(end.saturating_sub(begin), end);
            }
            continue;
        };
        // Every frame has to be decoded, but only the newest one is worth showing.
        let begin = now();
        let until = held.as_ref().map(|held| held.until);
        let mut newest = held.take().map(|held| (held.picture, held.times));
        let mut surplus = newest.is_some();
        for frame in waiting_now(first, frames, pace) {
            pace.taken();
            stage.report.came(&frame);
            if broken && !frame.keyframe {
                meter.skipped();
                continue;
            }
            let decoded = stage.player.decode(&frame.data);
            if method != stage.player.method() {
                method = stage.player.method();
                meter.decodes_with(method);
                let text = "The graphics chip cannot decode this video, so the processor does \
                            it. That is slower.";
                say(text);
                board.say(Tone::Warning, text, now());
            }
            match decoded {
                Ok(picture) => {
                    broken = false;
                    let times = Way {
                        arrived: frame.at,
                        begin,
                        decoded: now(),
                        network: frame.delay,
                    };
                    if newest.replace((picture, times)).is_some() {
                        if std::mem::take(&mut surplus) {
                            stage.report.surplus += 1;
                        } else {
                            stage.replaced();
                        }
                    }
                }
                Err(e) => {
                    // Said once for each time that it goes wrong, not for every frame.
                    if !broken {
                        say(&format!("a frame could not be decoded: {e}"));
                    }
                    stage.report.errors += 1;
                    meter.skipped();
                    broken = true;
                    wishes.damaged();
                }
            }
        }
        if let Some((picture, times)) = newest {
            let until = until.or_else(|| next_turn(&mut hold));
            if let Some(until) = until {
                stage.has_decoded(begin);
                held = Some(Held {
                    picture,
                    times,
                    until,
                    decoding: now().saturating_sub(begin),
                });
                continue;
            }
            stage.draw(picture, &times)?;
            if let Some(hold) = &mut hold {
                let end = now();
                hold.drawn(end.saturating_sub(begin), end);
            }
        }
    }
}

/// Frames that nobody has decoded yet: maybe one that was taken out already, and the others.
type Rest = (Option<Arrived>, Receiver<Arrived>);

/// So many frames may be between the two threads. They are in the graphics chip already,
/// and more would only wait there.
const BETWEEN: usize = 2;

/// Another thread gives the frames to the graphics chip, so that it decodes the next one
/// while this thread draws. Returns once no more frames can come, or with the rest of them
/// if the chip cannot decode this video.
fn overlapping(
    stage: &mut Stage,
    feeder: Feeder,
    frames: Receiver<Arrived>,
) -> Result<Option<Rest>, Box<dyn Error>> {
    let shared = stage.shared;
    shared.load.overlaps(true);
    let (give, take) = mpsc::sync_channel(BETWEEN);
    thread::scope(|threads| {
        // Gone when the drawing ends, also after an error, so that the other thread ends.
        let drawing = Arc::new(());
        let watch = Arc::downgrade(&drawing);
        let feeding = thread::Builder::new().name("decoder".into());
        let feeding =
            feeding.spawn_scoped(threads, move || feed(feeder, frames, &give, &watch, shared))?;
        let result = draw_decoded(stage, &take);
        drop((take, drawing));
        let fed = feeding.join().map_err(|_| "the decoder crashed")?;
        result?;
        // This is always the first part, so there is nothing of these yet.
        stage.report.frames = fed.report.frames;
        stage.report.network = fed.report.network;
        stage.report.errors += fed.report.errors;
        Ok(fed.refused)
    })
}

struct FeedEnd {
    report: Report,
    /// The frame that the graphics chip cannot decode, and what follows.
    refused: Option<Rest>,
}

fn feed(
    mut feeder: Feeder,
    frames: Receiver<Arrived>,
    give: &SyncSender<(Fed, Way)>,
    drawing: &Weak<()>,
    shared: &Shared,
) -> FeedEnd {
    let Shared {
        wishes,
        pace,
        meter,
        ..
    } = shared;
    let mut report = Report::default();
    let mut refused = None;
    // After an error, only a keyframe can be decoded.
    let mut broken = false;
    while drawing.strong_count() > 0 {
        let frame = match frames.recv_timeout(LOOK) {
            Ok(frame) => frame,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if broken && !frame.keyframe {
            pace.taken();
            report.came(&frame);
            meter.skipped();
            continue;
        }
        let begin = now();
        let fed = feeder.feed(&frame.data);
        if fed.is_err() && feeder.is_refused() {
            // Still counted as waiting, because it has to be decoded again.
            refused = Some((Some(frame), frames));
            break;
        }
        pace.taken();
        report.came(&frame);
        match fed {
            Ok(fed) => {
                broken = false;
                let times = Way {
                    arrived: frame.at,
                    begin,
                    decoded: begin,
                    network: frame.delay,
                };
                if give.send((fed, times)).is_err() {
                    break;
                }
            }
            Err(e) => {
                if !broken {
                    say(&format!("a frame could not be decoded: {e}"));
                }
                report.errors += 1;
                meter.skipped();
                broken = true;
                wishes.damaged();
            }
        }
    }
    FeedEnd { report, refused }
}

/// Draws what the other thread has given to the graphics chip, until that ends.
fn draw_decoded(stage: &mut Stage, decoded: &Receiver<(Fed, Way)>) -> Result<(), Box<dyn Error>> {
    let Shared {
        wishes,
        board,
        meter,
        load,
        ..
    } = stage.shared;
    let mut broken = false;
    loop {
        keep_up(load, wishes, board);
        let next = match decoded.recv_timeout(stage.patience()) {
            Ok(next) => Some(next),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        stage.look_for_changes()?;
        let Some(mut newest) = next else {
            stage.draw_again()?;
            continue;
        };
        // One is decoded while another is drawn. If there are more, we are late.
        for newer in decoded.try_iter().take(BETWEEN) {
            newest = newer;
            stage.replaced();
        }
        let (fed, mut times) = newest;
        match stage.player.finish(fed) {
            Ok(picture) => {
                broken = false;
                times.decoded = now();
                stage.draw(picture, &times)?;
            }
            Err(e) => {
                if !broken {
                    say(&format!("a frame could not be decoded: {e}"));
                }
                stage.report.errors += 1;
                meter.skipped();
                broken = true;
                wishes.damaged();
            }
        }
    }
}

/// Asks the host for fewer pictures if this computer cannot show all of them, and for
/// more when it can.
fn keep_up(load: &Load, wishes: &Wishes, board: &Board) {
    match load.step(now()) {
        Some(Step::Ask(every)) => {
            let busy = load.percent();
            say(&format!(
                "busy {busy}% of the time, asking for one of {every} pictures"
            ));
            wishes.one_of(every);
        }
        Some(Step::Cannot) => {
            let text = "This computer cannot keep up with the video. A smaller picture or \
                        fewer pictures per second would help.";
            board.say(Tone::Warning, text, now());
        }
        None => {}
    }
}

impl Report {
    fn came(&mut self, frame: &Arrived) {
        self.frames += 1;
        if let Some(delay) = frame.delay {
            self.network.add(delay);
        }
    }

    fn print(&self) {
        say(&format!(
            "{} frames arrived, {} shown, {} replaced by a newer one, {} more than the screen \
             can show, {} not taken by the desktop, {} decoding errors",
            self.frames, self.shown, self.replaced, self.surplus, self.hidden, self.errors
        ));
        for (name, times) in [
            ("shown on the host to arrived", &self.network),
            ("arrived to decoded", &self.decode),
            ("decoded to drawn", &self.draw),
            ("arrived to drawn", &self.here),
            ("shown on the host to drawn", &self.total),
        ] {
            if let Some(summary) = times.summary() {
                say(&format!("{name}: {summary}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::sync_channel;

    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_slow_decoder_still_shows_pictures() {
        let (sender, frames) = sync_channel(MOST);
        let pace = Pace::default();
        let arrive = |number: u8| {
            pace.arrived();
            let frame = Arrived {
                data: vec![number],
                keyframe: false,
                at: ms(0),
                delay: None,
            };
            sender.try_send(frame).unwrap();
        };
        (0..3).for_each(arrive);
        let mut seen = Vec::new();
        for turn in 1..=3 {
            let first = frames.try_recv().unwrap();
            for frame in waiting_now(first, &frames, &pace) {
                pace.taken();
                seen.push(frame.data[0]);
                // Another one always comes before this one is decoded.
                arrive(seen.len() as u8 + 2);
                assert!(seen.len() <= 3 * turn);
            }
            assert_eq!(seen.len(), 3 * turn);
        }
        assert_eq!(seen, (0..9).collect::<Vec<_>>());
    }

    #[test]
    fn frames_may_wait_only_while_the_desktop_holds_us_up() {
        let pace = Pace::default();
        for _ in 0..WAITING {
            assert!(pace.has_room(ms(1)));
            pace.arrived();
        }
        assert!(!pace.has_room(ms(1)));
        pace.draws();
        assert!(pace.has_room(ms(50)));
        // A normal drawing changes nothing, a long one gives time to catch up.
        pace.has_drawn(ms(50), ms(52));
        assert!(!pace.has_room(ms(53)));
        pace.has_drawn(ms(60), ms(220));
        assert!(pace.has_room(ms(379)));
        assert!(!pace.has_room(ms(381)));
        for _ in 0..WAITING {
            pace.taken();
        }
        assert!(pace.has_room(ms(381)));
        pace.draws();
        for _ in 0..MOST {
            pace.arrived();
        }
        assert!(!pace.has_room(ms(400)));
    }
}
