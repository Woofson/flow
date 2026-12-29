//! Sound through WASAPI: what the speakers play for hosts, and playing for clients.
//!
//! The speakers of the host are muted during a session. Windows hands over their sound all
//! the same, see [`crate::volume`]. How they were before is remembered in a file, so that
//! it can be put back after a crash too, or when speakers in a monitor come back.

use std::{
    error::Error,
    fs::{self, File},
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use flow_core::sound::{Player, RATE, SoundSender};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
            AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            AUDIO_VOLUME_NOTIFICATION_DATA,
            Endpoints::{
                IAudioEndpointVolume, IAudioEndpointVolumeCallback,
                IAudioEndpointVolumeCallback_Impl,
            },
            IAudioCaptureClient, IAudioClient, IAudioClock, IAudioRenderClient, IMMDevice,
            IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
                CoUninitialize,
            },
            Threading::{
                AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
                SetEvent, WaitForSingleObject,
            },
        },
    },
    core::{HSTRING, implement, w},
};

use crate::{
    system::now,
    volume::{self, Before, InUse, Unused, Volume},
};

pub type Failure = Box<dyn Error + Send + Sync>;

/// Bytes of one sample for both ears.
const STRIDE: usize = 8;
/// How much Windows may keep for us, in units of 100 ns. We use much less of it.
const BUFFER: i64 = 1_000_000;
/// Longer without sound means that nothing plays. Windows makes steps of about 10 ms.
const QUIET: Duration = Duration::from_millis(40);
/// How long to wait for sound before looking at the volume again.
const TURN_MS: u32 = 10;
/// How often to look whether other speakers are the default ones now.
const LOOK: Duration = Duration::from_millis(500);
/// Speakers in a monitor come back a moment after their screen.
const RETURN: Duration = Duration::from_secs(3);
/// Ending must not hang if Windows does.
const END: Duration = Duration::from_millis(500);

/// A thread that works with sound until this is dropped.
struct Worker {
    stop: Arc<AtomicBool>,
    done: Receiver<()>,
}

impl Worker {
    fn start(name: &str, work: impl FnOnce(&AtomicBool) + Send + 'static) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (finished, done) = mpsc::channel();
        let stopped = stop.clone();
        thread::Builder::new().name(name.into()).spawn(move || {
            work(&stopped);
            let _ = finished.send(());
        })?;
        Ok(Self { stop, done })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.done.recv_timeout(END);
    }
}

/// Sends the sound of this computer until it is dropped.
pub struct HostSound {
    missed: Arc<AtomicU64>,
    _worker: Worker,
}

impl HostSound {
    /// Works in the background. With `speakers`, the speakers play too. `failed` hears what
    /// goes wrong. Without speakers, it goes on once there are some.
    pub fn start(
        mut sender: SoundSender,
        speakers: bool,
        failed: impl FnMut(Failure) + Send + 'static,
    ) -> io::Result<Self> {
        let missed = Arc::new(AtomicU64::new(0));
        let counted = missed.clone();
        let work = move |stop: &AtomicBool| {
            keep_going(stop, failed, |device| {
                listen(device, &mut sender, speakers, &counted, stop)
            });
        };
        Worker::start("sound", work).map(|worker| Self {
            missed,
            _worker: worker,
        })
    }

    /// Samples that were played while we were too late to hear them.
    pub fn missed(&self) -> u64 {
        self.missed.load(Ordering::Relaxed)
    }
}

/// Plays the sound of the host until it is dropped.
pub struct Speaker {
    missed: Arc<AtomicU64>,
    _worker: Worker,
}

impl Speaker {
    /// `failed` hears what goes wrong. Without speakers, it goes on once there are some.
    pub fn start(
        player: Arc<Player>,
        failed: impl FnMut(Failure) + Send + 'static,
    ) -> io::Result<Self> {
        let missed = Arc::new(AtomicU64::new(0));
        let counted = missed.clone();
        let work = move |stop: &AtomicBool| {
            keep_going(stop, failed, |device| play(device, &player, &counted, stop));
        };
        Worker::start("speaker", work).map(|worker| Self {
            missed,
            _worker: worker,
        })
    }

    /// Samples that the speakers had to go on without, because we were too late.
    pub fn missed(&self) -> u64 {
        self.missed.load(Ordering::Relaxed)
    }
}

/// Does `work` with the default speakers, and again when that ends, because others may be
/// the default ones then. The same trouble is told only once.
fn keep_going(
    stop: &AtomicBool,
    mut failed: impl FnMut(Failure),
    mut work: impl FnMut(&Device) -> Result<(), Failure>,
) {
    let _com = Com::start();
    let _hurry = Hurry::start();
    let mut told = None;
    while !stop.load(Ordering::Relaxed) {
        let start = Instant::now();
        let result = Device::default().and_then(|device| work(&device));
        if let Err(e) = result {
            let text = e.to_string();
            // Speakers that go away also end the work, and that is no trouble.
            if start.elapsed() < LOOK && told.as_ref() != Some(&text) {
                failed(e);
                told = Some(text);
            }
            let wait = Instant::now();
            while wait.elapsed() < LOOK && !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Lets this thread use the sound functions.
struct Com(bool);

impl Com {
    fn start() -> Self {
        // SAFETY: takes no pointers. Undone in `drop`, on the same thread, if it worked.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: belongs to the call in `start`. Everything that uses it is gone.
            unsafe { CoUninitialize() };
        }
    }
}

/// Windows lets this thread go first, as it does for other programs with sound.
struct Hurry(Option<HANDLE>);

impl Hurry {
    fn start() -> Self {
        let mut index = 0;
        // SAFETY: the name is a constant that ends with a zero, `index` can be written.
        Self(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) }.ok())
    }
}

impl Drop for Hurry {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            // SAFETY: the handle is from `start`, on the same thread.
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}

/// Windows sets it when there is something to do.
struct Event(HANDLE);

impl Event {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: takes no pointers that have to be valid.
        unsafe { CreateEventW(None, false, false, None) }.map(Self)
    }

    fn wait(&self, ms: u32) {
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(self.0, ms) };
    }
}

// SAFETY: Windows lets every thread use the handle, and nothing here can change it.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

/// Wakes the thread with the sound when somebody changes the volume, so that the speakers
/// are on for as short as possible.
#[implement(IAudioEndpointVolumeCallback)]
struct Wake(Arc<Event>);

impl IAudioEndpointVolumeCallback_Impl for Wake_Impl {
    fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
        // SAFETY: the handle is open as long as we have the event.
        unsafe { SetEvent(self.0.0) }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and not used after this.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Speakers, or what Windows takes for some.
struct Device {
    device: IMMDevice,
    id: String,
}

impl Device {
    fn all() -> windows::core::Result<IMMDeviceEnumerator> {
        // SAFETY: only takes constants.
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
    }

    fn default() -> Result<Self, Failure> {
        // SAFETY: only takes constants.
        let device = unsafe { Self::all()?.GetDefaultAudioEndpoint(eRender, eConsole) };
        let device = device.map_err(|e| format!("Windows has no speakers to play to: {e}"))?;
        Self::new(device)
    }

    fn find(id: &str) -> Result<Self, Failure> {
        // SAFETY: the text ends with a zero and outlives the call.
        Self::new(unsafe { Self::all()?.GetDevice(&HSTRING::from(id)) }?)
    }

    fn new(device: IMMDevice) -> Result<Self, Failure> {
        // SAFETY: Windows gives a text that ends with a zero, and we have to free it. It is
        // not used after that.
        let id = unsafe {
            let text = device.GetId()?;
            let id = text.to_string();
            CoTaskMemFree(Some(text.0.cast()));
            id?
        };
        Ok(Self { device, id })
    }

    fn is_default(&self) -> bool {
        Self::default().is_ok_and(|now| now.id == self.id)
    }

    fn volume(&self) -> windows::core::Result<IAudioEndpointVolume> {
        // SAFETY: only takes constants. The type of the result belongs to what is asked.
        unsafe { self.device.Activate(CLSCTX_ALL, None) }
    }

    /// Opens it for two ears and 48,000 samples per second. Windows converts if needed.
    fn open(&self, flags: u32, event: &Event) -> windows::core::Result<IAudioClient> {
        const FLOAT: u16 = 3;
        let format = WAVEFORMATEX {
            wFormatTag: FLOAT,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * STRIDE as u32,
            nBlockAlign: STRIDE as u16,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let flags = flags
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // SAFETY: the format is whole and outlives the call. The event outlives the client:
        // both callers make it first, so it is dropped last.
        unsafe {
            let client: IAudioClient = self.device.Activate(CLSCTX_ALL, None)?;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &format, None)?;
            client.SetEventHandle(event.0)?;
            Ok(client)
        }
    }
}

/// The volume of the speakers, and what the client should hear of it.
struct Control {
    speakers: IAudioEndpointVolume,
    /// `None` if the speakers play too.
    silent: Option<(Volume, String)>,
    in_use: Option<InUse>,
    wake: IAudioEndpointVolumeCallback,
}

impl Control {
    /// Sets the event after every change.
    fn new(device: &Device, speakers: bool, event: &Arc<Event>) -> Result<Self, Failure> {
        let control = device.volume()?;
        let wake = Wake(event.clone()).into();
        // SAFETY: Windows and we both keep a reference to `wake`. Undone in `drop`.
        unsafe { control.RegisterControlChangeNotify(&wake) }?;
        if speakers {
            return Ok(Self {
                speakers: control,
                silent: None,
                in_use: None,
                wake,
            });
        }
        let memory = Memory::new()?;
        // First, so that nobody puts the speakers back after we have looked at them.
        let in_use = memory.in_use()?;
        // SAFETY: the calls take no pointers that have to be valid.
        let (level, muted) = unsafe {
            (
                control.GetMasterVolumeLevelScalar()?,
                control.GetMute()?.as_bool(),
            )
        };
        let mut all = memory.read()?;
        // If it is there already, a host muted it, and what is written is older and right.
        if !all.iter().any(|before| before.device == device.id) {
            all.push(Before {
                level,
                muted,
                device: device.id.clone(),
            });
            memory.write(&all)?;
        }
        let silent = Self {
            speakers: control,
            silent: Some((Volume::new(level), device.id.clone())),
            in_use: Some(in_use),
            wake,
        };
        // SAFETY: takes no pointers that have to be valid.
        unsafe { silent.speakers.SetMute(true, std::ptr::null()) }?;
        Ok(silent)
    }

    /// What to multiply the sound with now. Mutes the speakers again if a key has switched
    /// them on.
    fn gain(&mut self) -> windows::core::Result<f32> {
        let control = &self.speakers;
        // SAFETY: the calls take no pointers that have to be valid.
        unsafe {
            let level = control.GetMasterVolumeLevelScalar()?;
            let decibels = control.GetMasterVolumeLevel()?;
            let on = !control.GetMute()?.as_bool();
            let Some((volume, _)) = &mut self.silent else {
                return Ok(if on {
                    volume::gain(level, decibels)
                } else {
                    0.0
                });
            };
            if on {
                control.SetMute(true, std::ptr::null())?;
            }
            volume.look(level, on, now());
            if let Some(level) = volume.hold() {
                control.SetMasterVolumeLevelScalar(level, std::ptr::null())?;
            }
            Ok(volume.gain(decibels))
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        // SAFETY: belongs to the call in `new`.
        let _ = unsafe { self.speakers.UnregisterControlChangeNotify(&self.wake) };
        self.in_use = None;
        if let Some((_, device)) = &self.silent {
            // If this fails, it is tried again when the session ends.
            let _ = Memory::new().and_then(|memory| memory.restore(Some(device)));
        }
    }
}

/// How the speakers were. Kept until it is put back.
struct Memory(PathBuf);

impl Memory {
    fn new() -> io::Result<Self> {
        // Of the user, because the installed host may write nowhere else.
        let data = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "LOCALAPPDATA is not set"))?;
        let folder = Path::new(&data).join("remote-flow");
        fs::create_dir_all(&folder)?;
        Ok(Self(folder.join("speakers")))
    }

    fn read(&self) -> io::Result<Vec<Before>> {
        let mut text = Vec::new();
        match File::open(&self.0) {
            Ok(file) => file.take(volume::MAX_FILE).read_to_end(&mut text)?,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(volume::read(&String::from_utf8_lossy(&text)))
    }

    /// Never leaves a half-written file behind.
    fn write(&self, all: &[Before]) -> io::Result<()> {
        if all.is_empty() {
            return match fs::remove_file(&self.0) {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let new = self.0.with_extension("new");
        fs::write(&new, volume::write(all))?;
        fs::rename(&new, &self.0)
    }

    /// To be held for as long as speakers are silent.
    fn in_use(&self) -> io::Result<InUse> {
        InUse::start(&self.lock())
    }

    fn lock(&self) -> PathBuf {
        self.0.with_extension("lock")
    }

    /// Puts back one or all of the speakers. Returns true if there is nothing left to do. The
    /// others are not there now and wait for the next time. Another host that still keeps
    /// them silent does this when it ends.
    fn restore(&self, only: Option<&str>) -> io::Result<bool> {
        let Some(_unused) = Unused::now(&self.lock())? else {
            return Ok(true);
        };
        let mut all = self.read()?;
        let count = all.len();
        all.retain(|before| {
            only.is_some_and(|only| only != before.device) || put_back(before).is_err()
        });
        if all.len() < count {
            self.write(&all)?;
        }
        Ok(all.is_empty())
    }
}

fn put_back(before: &Before) -> Result<(), Failure> {
    let control = Device::find(&before.device)?.volume()?;
    // The volume first, so that they are never loud for a moment.
    // SAFETY: the calls take no pointers that have to be valid.
    unsafe {
        control.SetMasterVolumeLevelScalar(before.level, std::ptr::null())?;
        control.SetMute(before.muted, std::ptr::null())?;
    }
    Ok(())
}

/// Puts the speakers back that a session has left muted. With `wait`, their screen has just
/// come back, and they need a moment.
pub(crate) fn restore_leftovers(wait: bool) {
    // Sound needs a setup of the thread that the caller may not want.
    let work = move || {
        let _com = Com::start();
        let start = Instant::now();
        // There is nobody to tell. What is not put back stays in the file.
        while let Ok(false) = Memory::new().and_then(|memory| memory.restore(None)) {
            if !wait || start.elapsed() > RETURN {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    };
    let _ = thread::spawn(work).join();
}

/// Whether to go on with these speakers. Asks Windows only now and then.
struct Watch<'a> {
    stop: &'a AtomicBool,
    device: &'a Device,
    last: Instant,
}

impl<'a> Watch<'a> {
    fn new(stop: &'a AtomicBool, device: &'a Device) -> Self {
        let last = Instant::now();
        Self { stop, device, last }
    }

    fn go_on(&mut self) -> bool {
        if self.last.elapsed() > LOOK {
            self.last = Instant::now();
            if !self.device.is_default() {
                return false;
            }
        }
        !self.stop.load(Ordering::Relaxed)
    }
}

/// Sends what is played on this device, until `stop` or until it is not the default one.
fn listen(
    device: &Device,
    sender: &mut SoundSender,
    speakers: bool,
    missed: &AtomicU64,
    stop: &AtomicBool,
) -> Result<(), Failure> {
    let event = Arc::new(Event::new()?);
    let client = device.open(AUDCLNT_STREAMFLAGS_LOOPBACK, &event)?;
    // SAFETY: only asks for another part of the client.
    let capture: IAudioCaptureClient = unsafe { client.GetService() }?;
    let mut control = Control::new(device, speakers, &event)?;
    let mut before = control.gain()?;
    // SAFETY: the client is set up, and its event is set.
    unsafe { client.Start() }?;
    let mut samples: Vec<f32> = Vec::new();
    let mut last = now();
    // When the next sound should begin, unless nothing plays.
    let mut next: Option<Duration> = None;
    let mut watch = Watch::new(stop, device);
    while watch.go_on() {
        event.wait(TURN_MS);
        let gain = control.gain()?;
        // SAFETY: asks for a number.
        while unsafe { capture.GetNextPacketSize() }? > 0 {
            let (mut data, mut count, mut flags, mut time) = (std::ptr::null_mut(), 0, 0, 0);
            // SAFETY: all four can be written. The sound that Windows shows belongs to us
            // until `ReleaseBuffer`, and has `count` samples for both ears as floats, which
            // is the format that we asked for. If it is silent, it is not read.
            unsafe {
                capture.GetBuffer(&mut data, &mut count, &mut flags, None, Some(&mut time))?;
                samples.clear();
                let len = count as usize * 2;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    samples.resize(len, 0.0);
                } else {
                    samples.extend_from_slice(std::slice::from_raw_parts(data.cast(), len));
                }
                capture.ReleaseBuffer(count)?;
            }
            last = now();
            let known = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0;
            let began = if known {
                Duration::from_nanos(time.saturating_mul(100))
            } else {
                last
            };
            let broken = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
            if let Some(next) = next.filter(|_| broken && known) {
                let late = began.saturating_sub(next).as_secs_f64() * f64::from(RATE);
                missed.fetch_add(late as u64, Ordering::Relaxed);
            }
            let end = began + samples_time(count.into());
            next = Some(end);
            volume::fade(&mut samples, before, gain);
            before = gain;
            sender.add(&samples, end)?;
        }
        if next.is_some() && now().saturating_sub(last) > QUIET {
            next = None;
            sender.pause(now())?;
        }
    }
    // SAFETY: the client runs.
    let _ = unsafe { client.Stop() };
    sender.pause(now())?;
    Ok(())
}

fn samples_time(count: u64) -> Duration {
    Duration::from_nanos(count * 1_000_000_000 / u64::from(RATE))
}

/// Plays on this device, until `stop` or until it is not the default one.
fn play(
    device: &Device,
    player: &Player,
    missed: &AtomicU64,
    stop: &AtomicBool,
) -> Result<(), Failure> {
    let event = Event::new()?;
    let client = device.open(0, &event)?;
    // SAFETY: the calls only ask for parts of the client and numbers, which can be written.
    let (out, clock, step): (IAudioRenderClient, IAudioClock, i64) = unsafe {
        let mut step = 0;
        client.GetDevicePeriod(Some(&mut step), None)?;
        (client.GetService()?, client.GetService()?, step)
    };
    // SAFETY: asks for a number.
    let frequency = unsafe { clock.GetFrequency() }?.max(1);
    // Windows takes one step at a time and then wakes us. A bit more than that is ready, so
    // that nothing left means that we were too late.
    let step = (step.max(0) as u64 * u64::from(RATE)).div_ceil(10_000_000);
    // SAFETY: asks for a number.
    let room = unsafe { client.GetBufferSize() }?;
    let wanted = ((step + step / 4) as u32).clamp(1, room);
    let mut samples = vec![0.0; wanted as usize * 2];
    let (mut written, mut started) = (0u64, false);
    let mut last = Instant::now();
    let mut watch = Watch::new(stop, device);
    while watch.go_on() {
        if started {
            event.wait(100);
        }
        // SAFETY: asks for a number.
        let ready = unsafe { client.GetCurrentPadding() }?;
        if started && ready == 0 {
            // All of it was taken. What lasted longer than it was silent.
            let late = last.elapsed().as_secs_f64() * f64::from(RATE) - f64::from(wanted);
            missed.fetch_add(late.max(0.0) as u64, Ordering::Relaxed);
        }
        last = Instant::now();
        let count = wanted.saturating_sub(ready);
        if count == 0 {
            continue;
        }
        let (mut position, mut time) = (0, 0);
        // SAFETY: both can be written.
        unsafe { clock.GetPosition(&mut position, Some(&mut time)) }?;
        let played = position as f64 / frequency as f64;
        let ahead = (written as f64 / f64::from(RATE) - played).max(0.0);
        let since = if started {
            Duration::from_nanos(time.saturating_mul(100))
        } else {
            now()
        };
        let heard = since + Duration::try_from_secs_f64(ahead).unwrap_or_default();
        let samples = &mut samples[..count as usize * 2];
        player.fill(samples, heard);
        // SAFETY: Windows gives room for `count` samples for both ears as floats, which is
        // the format that we asked for. It is ours until `ReleaseBuffer`.
        unsafe {
            let data = out.GetBuffer(count)?;
            std::ptr::copy_nonoverlapping(samples.as_ptr(), data.cast::<f32>(), samples.len());
            out.ReleaseBuffer(count, 0)?;
        }
        written += u64::from(count);
        if !started {
            // SAFETY: the client is set up, and its event is set.
            unsafe { client.Start() }?;
            started = true;
        }
    }
    // SAFETY: the client runs, or stopping it does nothing.
    let _ = unsafe { client.Stop() };
    Ok(())
}
