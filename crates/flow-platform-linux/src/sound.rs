//! Sound through PipeWire: a virtual speaker for hosts, and playing for clients.
//!
//! The virtual speaker is the default one during a session, so that programs play to it.
//! It belongs to this program, and PipeWire removes it however the program ends. The
//! choice of the default speaker is remembered in a file, and the helper process puts it
//! back if the host is killed.

use std::{
    cell::{Cell, RefCell},
    error::Error,
    fs::{self, File, OpenOptions},
    io::{self, Cursor, ErrorKind},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use flow_core::sound::{Player, RATE, SoundSender};
use pipewire::{
    channel,
    context::ContextRc,
    core::{CoreRc, Listener as CoreListener, PW_ID_CORE},
    keys,
    main_loop::MainLoopRc,
    metadata::{Metadata, MetadataListener},
    properties::{PropertiesBox, properties},
    proxy::ProxyT,
    registry::GlobalObject,
    spa::{
        param::{
            ParamType,
            audio::{AudioFormat, AudioInfoRaw, MAX_CHANNELS},
        },
        pod::{Object, Pod, Property, Value, ValueArray, serialize::PodSerializer},
        sys::{SPA_AUDIO_CHANNEL_FL, SPA_AUDIO_CHANNEL_FR, SPA_PROP_channelVolumes},
        utils::{Direction, SpaTypes, dict::DictRef},
    },
    stream::{Stream, StreamBox, StreamFlags, StreamState},
    types::ObjectType,
};

use crate::{hyprland::runtime_dir, now};

/// The name of the virtual speaker for programs, and the one that people see.
const NAME: &str = "remote-flow";
const TITLE: &str = "Remote Client";
/// Where PipeWire keeps the speaker that the user has chosen.
const CHOSEN: &str = "default.configured.audio.sink";
/// The file with the choice that has to be put back.
const SPEAKER: &str = "speaker";
const JSON: &str = "Spa:String:JSON";
/// Ending must not hang if PipeWire does.
const END: Duration = Duration::from_millis(500);
const WAIT: Duration = Duration::from_secs(2);
/// PipeWire works in steps of so many samples. It rounds others down to a power of two, and
/// very small steps leave no room when the computer is busy.
const STEP: usize = 256;
/// Bytes of one sample for both ears.
const STRIDE: usize = 8;
/// The most samples that are played or heard at once.
const MOST: usize = 8192;
/// So many blocks can wait to be encoded.
const BLOCKS: usize = 32;

pub type Failure = Box<dyn Error + Send + Sync>;

/// A thread that works with PipeWire until this is dropped.
struct Worker {
    stop: channel::Sender<()>,
    done: Receiver<()>,
}

impl Worker {
    fn start(
        name: &str,
        work: impl FnOnce(channel::Receiver<()>) -> Result<(), Failure> + Send + 'static,
        failed: impl FnOnce(Failure) + Send + 'static,
    ) -> io::Result<Self> {
        let (stop, stopped) = channel::channel();
        let (finished, done) = mpsc::channel();
        thread::Builder::new().name(name.into()).spawn(move || {
            if let Err(e) = work(stopped) {
                failed(e);
            }
            let _ = finished.send(());
        })?;
        Ok(Self { stop, done })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        let _ = self.done.recv_timeout(END);
    }
}

/// Counts the samples that PipeWire went on without us.
#[derive(Clone, Default)]
struct Missed(Arc<AtomicU64>);

/// Compares PipeWire's clock with what we did.
struct Follow {
    missed: Missed,
    /// What the clock should say next time.
    next: Option<u64>,
    /// Set when nothing plays for a while. The clock goes on, and nothing is missed.
    paused: Arc<AtomicBool>,
}

impl Follow {
    fn new(missed: Missed) -> Self {
        Self {
            missed,
            next: None,
            paused: Arc::default(),
        }
    }

    /// Now we take or give `count` samples, and the clock says `ticks`.
    fn step(&mut self, ticks: u64, count: usize) {
        if self.paused.swap(false, Ordering::Relaxed) {
            self.next = None;
        }
        if let Some(late) = self.next.and_then(|next| ticks.checked_sub(next)) {
            self.missed.0.fetch_add(late, Ordering::Relaxed);
        }
        self.next = Some(ticks + count as u64);
    }

    fn lose(&self, count: usize) {
        self.missed.0.fetch_add(count as u64, Ordering::Relaxed);
    }
}

/// Sends the sound of this computer until it is dropped.
pub struct HostSound {
    missed: Missed,
    _worker: Worker,
}

impl HostSound {
    /// Works in the background, so that the picture does not wait for it. With
    /// `speakers`, the ordinary speakers play too, and nothing is changed. `failed` hears
    /// what went wrong; everything else works without sound.
    pub fn start(
        sender: SoundSender,
        speakers: bool,
        failed: impl FnOnce(Failure) + Send + 'static,
    ) -> io::Result<Self> {
        let missed = Missed::default();
        let counted = missed.clone();
        let work = move |stopped| {
            if speakers {
                let pipe = Pipe::open()?;
                listen(&pipe, sender, counted, None, stopped)
            } else {
                be_the_speaker(sender, counted, stopped)
            }
        };
        Worker::start("sound", work, failed).map(|worker| Self {
            missed,
            _worker: worker,
        })
    }

    /// Samples that were played while we were too late to hear them.
    pub fn missed(&self) -> u64 {
        self.missed.0.load(Ordering::Relaxed)
    }
}

/// Plays the sound of the host until it is dropped.
pub struct Speaker {
    missed: Missed,
    _worker: Worker,
}

impl Speaker {
    pub fn start(
        player: Arc<Player>,
        failed: impl FnOnce(Failure) + Send + 'static,
    ) -> io::Result<Self> {
        let missed = Missed::default();
        let counted = missed.clone();
        let work = move |stopped| play(&player, counted, stopped);
        Worker::start("speaker", work, failed).map(|worker| Self {
            missed,
            _worker: worker,
        })
    }

    /// Samples that the speakers had to go on without, because we were too late.
    pub fn missed(&self) -> u64 {
        self.missed.0.load(Ordering::Relaxed)
    }
}

/// A connection to PipeWire.
struct Pipe {
    main: MainLoopRc,
    core: CoreRc,
    /// Why nothing works any more. It stays, because a lost connection never answers.
    failure: Rc<RefCell<Option<String>>>,
    /// The answer that `settle` waits for.
    awaited: Rc<Cell<Option<i32>>>,
    _listener: CoreListener,
}

impl Pipe {
    fn open() -> Result<Self, Failure> {
        pipewire::init();
        let main = MainLoopRc::new(None)?;
        let core = ContextRc::new(&main, None)?.connect_rc(None)?;
        let failure = Rc::new(RefCell::new(None));
        let awaited = Rc::new(Cell::new(None));
        let listener = core
            .add_listener_local()
            .done({
                let (main, awaited) = (main.clone(), awaited.clone());
                move |id, seq| {
                    if id == PW_ID_CORE && awaited.get() == Some(seq.seq()) {
                        awaited.set(None);
                        main.quit();
                    }
                }
            })
            .error({
                let (main, failure) = (main.clone(), failure.clone());
                move |id, _, _, message| {
                    // Other objects can come and go.
                    if id == PW_ID_CORE {
                        failure.replace(Some(message.into()));
                        main.quit();
                    }
                }
            })
            .register();
        Ok(Self {
            main,
            core,
            failure,
            awaited,
            _listener: listener,
        })
    }

    /// Runs until somebody ends the loop.
    fn run(&self) -> Result<(), Failure> {
        if self.failure.borrow().is_none() {
            self.main.run();
        }
        match &*self.failure.borrow() {
            Some(failure) => Err(failure.as_str().into()),
            None => Ok(()),
        }
    }

    /// Returns when the session manager has completed our node, or at the `end`. Before that,
    /// the node forgets the volume it is given.
    fn wait_for_ports(&self, node: u32, end: &Cell<bool>) -> Result<(), Failure> {
        let registry = self.core.get_registry_rc()?;
        let complete = Rc::new(Cell::new(false));
        let _listener = registry
            .add_listener_local()
            .global({
                let (main, complete) = (self.main.clone(), complete.clone());
                move |global| {
                    let owner = global.props.and_then(|props| props.get("node.id"));
                    if global.type_ == ObjectType::Port
                        && owner.and_then(|id| id.parse().ok()) == Some(node)
                    {
                        complete.set(true);
                        main.quit();
                    }
                }
            })
            .register();
        while !complete.get() && !end.get() {
            self.run()?;
        }
        Ok(())
    }

    /// Something that PipeWire has now, if there is any like this.
    fn find<T: ProxyT>(
        &self,
        wanted: impl Fn(&GlobalObject<&DictRef>) -> bool + 'static,
    ) -> Result<Option<T>, Failure> {
        let registry = self.core.get_registry_rc()?;
        let found = Rc::new(RefCell::new(None));
        let listener = registry
            .add_listener_local()
            .global({
                let found = found.clone();
                move |global| {
                    if wanted(global) {
                        found.replace(Some(global.to_owned()));
                    }
                }
            })
            .register();
        self.settle()?;
        drop(listener);
        let found = found.take();
        Ok(found.map(|found| registry.bind(&found)).transpose()?)
    }

    /// Returns when PipeWire has done everything that it was asked for so far.
    fn settle(&self) -> Result<(), Failure> {
        self.awaited.set(Some(self.core.sync(0)?.seq()));
        while self.awaited.get().is_some() {
            self.run()?;
        }
        Ok(())
    }
}

/// Sets the volume of the virtual speaker. This must not go through PipeWire like a volume
/// control does: it would wait for our answer and not read it. And `Stream::set_control`
/// of pipewire 0.10.1 leaves out the end mark that the C function reads up to.
#[allow(unsafe_code, reason = "the library has no safe function for this")]
fn full_volume(stream: &Stream) -> Result<(), Failure> {
    let volumes = Value::ValueArray(ValueArray::Float(vec![1.0; 2]));
    let param = pod(Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Props.as_raw(),
        properties: vec![Property::new(SPA_PROP_channelVolumes, volumes)],
    })?;
    let param = Pod::from_bytes(&param).ok_or("volume")?;
    // SAFETY: the stream is alive, and this is the thread of its loop. The function only
    // reads the parameter, which is whole and lives until after the call.
    let result = unsafe {
        pipewire::sys::pw_stream_set_param(
            stream.as_raw_ptr(),
            ParamType::Props.as_raw(),
            param.as_raw_ptr(),
        )
    };
    if result < 0 {
        return Err(io::Error::from_raw_os_error(-result).into());
    }
    Ok(())
}

fn pod(object: Object) -> Result<Vec<u8>, Failure> {
    let start = Cursor::new(Vec::new());
    let (end, _) = PodSerializer::serialize(start, &Value::Object(object))?;
    Ok(end.into_inner())
}

/// The speaker that the user has chosen. Follows every change.
struct Chosen {
    metadata: Metadata,
    /// As PipeWire writes it. `None` if there is no choice.
    now: Rc<RefCell<Option<String>>>,
    _listener: MetadataListener,
}

impl Chosen {
    fn find(pipe: &Pipe) -> Result<Self, Failure> {
        let metadata: Metadata = pipe
            .find(|global| {
                let name = global.props.and_then(|props| props.get("metadata.name"));
                global.type_ == ObjectType::Metadata && name == Some("default")
            })?
            .ok_or("no program manages the speakers")?;
        let now = Rc::new(RefCell::new(None));
        let listener = metadata
            .add_listener_local()
            .property({
                let now = now.clone();
                move |subject, key, _, value| {
                    // Without a key, everything is removed.
                    if subject == 0 && key.is_none_or(|key| key == CHOSEN) {
                        now.replace(value.map(str::to_owned));
                    }
                    0
                }
            })
            .register();
        pipe.settle()?;
        Ok(Self {
            metadata,
            now,
            _listener: listener,
        })
    }

    fn set(&self, value: Option<&str>) {
        let kind = value.map(|_| JSON);
        self.metadata.set_property(0, CHOSEN, kind, value);
    }

    fn is_ours(&self) -> bool {
        self.now.borrow().as_deref().is_some_and(is_ours)
    }
}

fn is_ours(value: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(value).is_ok_and(|value| value["name"] == NAME)
}

/// Remembers the choice of the speaker while ours is in its place. Only one program at a
/// time has the lock.
struct Memory {
    file: PathBuf,
    _lock: File,
}

impl Memory {
    fn lock(folder: &Path) -> io::Result<Self> {
        fs::create_dir_all(folder)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(folder.join("sound.lock"))?;
        lock.try_lock()?;
        Ok(Self {
            file: folder.join(SPEAKER),
            _lock: lock,
        })
    }

    fn folder() -> Result<PathBuf, Failure> {
        Ok(runtime_dir()?.join("remote-flow"))
    }

    /// An empty text means that there was no choice.
    fn write(&self, value: Option<&str>) -> io::Result<()> {
        fs::write(&self.file, value.unwrap_or_default())
    }

    fn read(&self) -> io::Result<Option<String>> {
        match fs::read_to_string(&self.file) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Puts the old choice back, unless the user has made another one since.
    fn restore(&self, pipe: &Pipe, chosen: &Chosen) -> Result<(), Failure> {
        let Some(before) = self.read()? else {
            return Ok(());
        };
        if chosen.is_ours() {
            chosen.set(Some(&before[..]).filter(|before| !before.is_empty()));
            pipe.settle()?;
        }
        Ok(fs::remove_file(&self.file)?)
    }
}

/// Whether the choice of the speaker still has to be put back, by this host or another one.
pub(crate) fn has_leftovers() -> bool {
    Memory::folder().is_ok_and(|folder| folder.join(SPEAKER).exists())
}

/// Runs in the helper process after the host is gone: puts the choice of the speaker back
/// if the host did not do so.
pub fn restore_leftovers() -> Result<(), Failure> {
    let folder = Memory::folder()?;
    let start = Instant::now();
    // The kernel can take a moment to release the lock. If another host has it, that one
    // has restored everything already.
    let memory = loop {
        match Memory::lock(&folder) {
            Ok(memory) => break memory,
            Err(_) if start.elapsed() < WAIT => thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.into()),
        }
    };
    if memory.read()?.is_none() {
        return Ok(());
    }
    let pipe = Pipe::open()?;
    let chosen = Chosen::find(&pipe)?;
    memory.restore(&pipe, &chosen)
}

fn be_the_speaker(
    sender: SoundSender,
    missed: Missed,
    stopped: channel::Receiver<()>,
) -> Result<(), Failure> {
    let memory = Memory::lock(&Memory::folder()?)
        .map_err(|e| format!("another host on this computer may have the sound: {e}"))?;
    let pipe = Pipe::open()?;
    let chosen = Chosen::find(&pipe)?;
    // From a host that was killed together with its helper.
    memory.restore(&pipe, &chosen)?;
    let result = listen(&pipe, sender, missed, Some((&memory, &chosen)), stopped);
    // Before the virtual speaker is gone, programs move back to the old one.
    let restored = memory.restore(&pipe, &chosen).or_else(|_| {
        // The connection may be what is broken.
        let pipe = Pipe::open()?;
        memory.restore(&pipe, &Chosen::find(&pipe)?)
    });
    result.and(restored)
}

fn format() -> Result<Vec<u8>, Failure> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(2);
    let mut position = [0; MAX_CHANNELS];
    position[..2].copy_from_slice(&[SPA_AUDIO_CHANNEL_FL, SPA_AUDIO_CHANNEL_FR]);
    info.set_position(position);
    pod(Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    })
}

/// What the virtual speaker and the ordinary programs have in common.
fn about() -> PropertiesBox {
    let latency = format!("{STEP}/{RATE}");
    properties! {
        *keys::MEDIA_TYPE => "Audio",
        *keys::NODE_NAME => NAME,
        *keys::NODE_DESCRIPTION => TITLE,
        *keys::APP_NAME => TITLE,
        *keys::NODE_LATENCY => latency,
    }
}

/// What the encoder hears about.
enum Block {
    /// The last sample was heard at this time.
    Samples(Vec<f32>, Duration),
    Pause(Duration),
}

/// Encodes and sends in a thread of its own, because the one with the samples must never
/// wait. Used blocks go back to it. Ends when nobody can send blocks any more.
fn encode(
    mut sender: SoundSender,
    blocks: &Receiver<Block>,
    used: &SyncSender<Vec<f32>>,
) -> Result<(), flow_core::sound::Error> {
    for block in blocks {
        match block {
            Block::Samples(samples, end) => {
                sender.add(&samples, end)?;
                let _ = used.try_send(samples);
            }
            Block::Pause(now) => sender.pause(now)?,
        }
    }
    Ok(())
}

/// Sends what is played until `stopped`. Without a `choice` to replace, we only listen to
/// the ordinary speakers.
fn listen(
    pipe: &Pipe,
    sender: SoundSender,
    missed: Missed,
    choice: Option<(&Memory, &Chosen)>,
    stopped: channel::Receiver<()>,
) -> Result<(), Failure> {
    let mut about = about();
    if choice.is_none() {
        about.insert(*keys::MEDIA_CATEGORY, "Capture");
        about.insert(*keys::STREAM_CAPTURE_SINK, "true");
    } else {
        about.insert(*keys::MEDIA_CLASS, "Audio/Sink");
        about.insert("node.virtual", "true");
        // A new session must not be silent because the last one was.
        about.insert("state.restore-props", "false");
        // It would have to wake up first, and the first sound would come late.
        about.insert("session.suspend-timeout-seconds", "0");
    }
    let stream = StreamBox::new(&pipe.core, NAME, about)?;
    let connected = Rc::new(Cell::new(false));
    let fail = {
        let (main, failure) = (pipe.main.clone(), pipe.failure.clone());
        move |text: String| {
            failure.replace(Some(text));
            main.quit();
        }
    };
    // Pauses need room too, so that a block never gets lost because of them.
    let (blocks, inbox) = mpsc::sync_channel(BLOCKS * 2);
    let (used, empty) = mpsc::sync_channel(BLOCKS);
    for _ in 0..BLOCKS {
        let _ = used.try_send(Vec::with_capacity(MOST * 2));
    }
    let (broken, breaks) = channel::channel::<String>();
    let _breaks = breaks.attach(pipe.main.loop_(), fail.clone());
    thread::Builder::new()
        .name("sound encoder".into())
        .spawn(move || {
            if let Err(e) = encode(sender, &inbox, &used) {
                let _ = broken.send(e.to_string());
            }
        })?;
    // `process` runs in a thread of its own, so it shares nothing with the other one.
    let pauses = blocks.clone();
    let mut follow = Follow::new(missed);
    let paused = follow.paused.clone();
    let _listener = stream
        .add_local_listener_with_user_data(())
        .state_changed({
            let (main, connected) = (pipe.main.clone(), connected.clone());
            move |_, (), _, new| match new {
                StreamState::Error(text) => fail(text),
                StreamState::Paused => {
                    if !connected.replace(true) {
                        main.quit();
                    }
                    paused.store(true, Ordering::Relaxed);
                    let _ = pauses.try_send(Block::Pause(now()));
                }
                _ => {}
            }
        })
        .process(move |stream, ()| {
            while let Some(mut buffer) = stream.dequeue_buffer() {
                let Some(data) = buffer.datas_mut().first_mut() else {
                    continue;
                };
                let (from, len) = (data.chunk().offset(), data.chunk().size());
                let (from, len) = (from as usize, len as usize);
                let heard = data.data().and_then(|data| data.get(from..from + len));
                let (parts, _) = heard.unwrap_or_default().as_chunks::<4>();
                if let Ok(time) = stream.time() {
                    follow.step(time.ticks(), parts.len() / 2);
                }
                // Without an empty block, the encoder is far behind.
                let Ok(mut samples) = empty.try_recv() else {
                    follow.lose(parts.len() / 2);
                    continue;
                };
                samples.clear();
                samples.extend(parts.iter().map(|part| f32::from_le_bytes(*part)));
                let _ = blocks.try_send(Block::Samples(samples, now()));
            }
        })
        .register()?;
    let format = format()?;
    let mut params = [Pod::from_bytes(&format).ok_or("sound format")?];
    let mut flags = StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
    if choice.is_none() {
        flags |= StreamFlags::AUTOCONNECT;
    }
    stream.connect(Direction::Input, None, flags, &mut params)?;
    let end = Rc::new(Cell::new(false));
    let _stopped = stopped.attach(pipe.main.loop_(), {
        let (main, end) = (pipe.main.clone(), end.clone());
        move |()| {
            end.set(true);
            main.quit();
        }
    });
    while !connected.get() && !end.get() {
        pipe.run()?;
    }
    if let Some((memory, chosen)) = choice
        && !end.get()
    {
        // It must be complete, with a volume, before programs see it as the default. A volume
        // slider that finds no volume there shows zero, and Waybar's then sets it to zero.
        pipe.wait_for_ports(stream.node_id(), &end)?;
        full_volume(&stream)?;
        pipe.settle()?;
        if !end.get() && !chosen.is_ours() {
            memory.write(chosen.now.borrow().as_deref())?;
            chosen.set(Some(&serde_json::json!({ "name": NAME }).to_string()));
        }
    }
    while !end.get() {
        pipe.run()?;
    }
    Ok(())
}

fn play(
    player: &Arc<Player>,
    missed: Missed,
    stopped: channel::Receiver<()>,
) -> Result<(), Failure> {
    let pipe = Pipe::open()?;
    let mut about = about();
    about.insert(*keys::MEDIA_CATEGORY, "Playback");
    about.insert(*keys::MEDIA_ROLE, "Game");
    let stream = StreamBox::new(&pipe.core, NAME, about)?;
    let (main, failure) = (pipe.main.clone(), pipe.failure.clone());
    let player = player.clone();
    let mut samples = vec![0.0; MOST * 2];
    let mut follow = Follow::new(missed);
    let paused = follow.paused.clone();
    // `process` runs in a thread of its own, so it shares nothing with the other one.
    let _listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(move |_, (), _, new| match new {
            StreamState::Error(text) => {
                failure.replace(Some(text));
                main.quit();
            }
            StreamState::Paused => paused.store(true, Ordering::Relaxed),
            _ => {}
        })
        .process(move |stream, ()| {
            // How long until the speakers play what is written now.
            let time = stream.time();
            let ahead = time.as_ref().map_or(Duration::ZERO, |time| {
                let (ticks, rate) = (time.delay().max(0) as f64, time.rate());
                let seconds = ticks * f64::from(rate.num) / f64::from(rate.denom.max(1));
                Duration::try_from_secs_f64(seconds).unwrap_or_default()
            });
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let requested = buffer.requested() as usize;
            let Some(data) = buffer.datas_mut().first_mut() else {
                return;
            };
            let Some(bytes) = data.data() else {
                return;
            };
            let mut count = (bytes.len() / STRIDE).min(MOST);
            if requested > 0 {
                count = count.min(requested);
            }
            if let Ok(time) = &time {
                follow.step(time.ticks(), count);
            }
            let samples = &mut samples[..count * 2];
            player.fill(samples, now() + ahead);
            let (parts, _) = bytes.as_chunks_mut::<4>();
            for (part, sample) in parts.iter_mut().zip(samples) {
                *part = sample.to_le_bytes();
            }
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = STRIDE as i32;
            *chunk.size_mut() = (count * STRIDE) as u32;
        })
        .register()?;
    let format = format()?;
    let mut params = [Pod::from_bytes(&format).ok_or("sound format")?];
    let flags = StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
    stream.connect(Direction::Output, None, flags, &mut params)?;
    let end = Rc::new(Cell::new(false));
    let _stopped = stopped.attach(pipe.main.loop_(), {
        let (main, end) = (pipe.main.clone(), end.clone());
        move |()| {
            end.set(true);
            main.quit();
        }
    });
    while !end.get() {
        pipe.run()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_was_missed_counts() {
        let missed = Missed::default();
        let mut follow = Follow::new(missed.clone());
        for ticks in [1000, 1256, 1512, 2024, 2280] {
            follow.step(ticks, 256);
        }
        follow.paused.store(true, Ordering::Relaxed);
        follow.step(9000, 256);
        follow.step(9256, 256);
        assert_eq!(missed.0.load(Ordering::Relaxed), 256);
    }

    /// Asks PipeWire's own tools, so that this does not depend on the code it checks.
    fn ask(program: &str, arguments: &[&str]) -> String {
        let mut command = std::process::Command::new(program);
        let output = command.args(arguments).env("LC_ALL", "C").output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    }

    fn wait_for(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(5), "{what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Changes the default speaker for a moment. Not while a host runs.
    #[test]
    #[ignore = "needs a desktop with PipeWire"]
    fn the_virtual_speaker_comes_and_goes() {
        let speaker = || ask("pactl", &["get-default-sink"]).trim().to_owned();
        let choice = || ask("pw-metadata", &["0", CHOSEN]);
        let (before, chosen) = (speaker(), choice());
        assert_ne!(before, NAME);
        let loudness = ask("pactl", &["get-sink-volume", &before]);
        for _ in 0..6 {
            let sender = SoundSender::new(|_| {}).unwrap();
            let failed = |e| eprintln!("failed: {e}");
            let sound = HostSound::start(sender, false, failed).unwrap();
            wait_for("our speaker is the default", || speaker() == NAME);
            let volume = || ask("pactl", &["get-sink-volume", NAME]);
            // Long enough for other programs, like a volume slider, to react.
            thread::sleep(Duration::from_millis(300));
            assert!(volume().contains("100%"), "{}", volume());
            assert!(ask("pactl", &["get-sink-mute", NAME]).contains("no"));
            // Volume keys use this one.
            ask("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", "0.3"]);
            wait_for("the volume can be changed", || volume().contains("30%"));
            ask("pactl", &["set-sink-mute", NAME, "1"]);
            drop(sound);
            wait_for("the old speaker is back", || speaker() == before);
            assert_eq!(ask("pactl", &["get-sink-volume", &before]), loudness);
            assert_eq!(choice(), chosen);
        }
    }

    #[test]
    fn our_speaker_is_known_by_its_name() {
        assert!(is_ours(r#"{"name":"remote-flow"}"#));
        assert!(is_ours(r#"{ "name": "remote-flow" }"#));
        assert!(!is_ours(r#"{"name":"alsa_output.usb"}"#));
        assert!(!is_ours("remote-flow"));
    }

    #[test]
    fn the_old_choice_is_remembered_by_one_program_only() {
        let folder = std::env::temp_dir().join(format!("flow-sound-{}", std::process::id()));
        let memory = Memory::lock(&folder).unwrap();
        assert!(Memory::lock(&folder).is_err());
        assert_eq!(memory.read().unwrap(), None);
        memory.write(Some("x")).unwrap();
        assert_eq!(memory.read().unwrap().as_deref(), Some("x"));
        memory.write(None).unwrap();
        assert_eq!(memory.read().unwrap().as_deref(), Some(""));
        drop(memory);
        // A program that another test starts right now has the file too, for a moment.
        let start = std::time::Instant::now();
        while Memory::lock(&folder).is_err() {
            assert!(start.elapsed().as_secs() < 5, "the lock is still taken");
            std::thread::yield_now();
        }
        fs::remove_dir_all(&folder).unwrap();
    }
}
