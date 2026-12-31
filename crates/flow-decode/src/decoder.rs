//! Decoding HEVC with FFmpeg: on the graphics chip, or on the processor if it has to be.

use std::{
    ffi::{CStr, CString},
    fmt, ptr, slice,
    str::FromStr,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

use ash::{
    ext, khr,
    vk::{self, Handle},
};
use ffmpeg_sys_next as ff;

use crate::{
    colour::Standard,
    error::{Error, check},
    player::Pane,
};

pub const NVIDIA: u32 = 0x10de;
const ONLY: &str = "only 8-bit 4:2:0 video can be shown so far";

/// The processor gets slower again with too many threads.
const MAX_THREADS: usize = 16;

/// Pictures in use besides those that the decoder needs: the one on the screen, and the
/// one that is drawn next.
const SPARE: i32 = 2;
/// The same if another thread feeds the decoder: some more are on their way.
const SPARE_AHEAD: i32 = SPARE + 4;

/// Which method to decode with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wish {
    /// The one that suits the graphics chip.
    #[default]
    Automatic,
    /// Another one, if this computer cannot do it.
    Rather(Method),
    /// This one or none.
    Must(Method),
}

/// How video is decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// The same on every make. The fastest one on NVIDIA.
    Vulkan,
    /// The usual one on Linux for AMD and Intel. Not for Windows.
    Vaapi,
    /// On the processor. Slower, but works for everything that FFmpeg knows.
    Software,
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Vulkan => "vulkan",
            Self::Vaapi => "vaapi",
            Self::Software => "software",
        })
    }
}

impl FromStr for Method {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "vulkan" => Ok(Self::Vulkan),
            "vaapi" => Ok(Self::Vaapi),
            "software" => Ok(Self::Software),
            _ => Err("expected vulkan, vaapi or software"),
        }
    }
}

/// A counted reference to something of FFmpeg's.
struct Buffer(*mut ff::AVBufferRef);

impl Buffer {
    fn another(&self) -> Result<Self, Error> {
        // SAFETY: `self.0` is a valid reference for as long as `self` lives.
        let buffer = unsafe { ff::av_buffer_ref(self.0) };
        if buffer.is_null() {
            return Err(Error::Missing("out of memory"));
        }
        Ok(Self(buffer))
    }

    /// Gives the reference away.
    fn into_raw(self) -> *mut ff::AVBufferRef {
        let raw = self.0;
        std::mem::forget(self);
        raw
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: we own this reference, and nobody uses it after this.
        unsafe { ff::av_buffer_unref(&mut self.0) };
    }
}

/// The graphics chip, opened by FFmpeg and shared with the part that draws.
pub struct Vulkan {
    pub entry: ash::Entry,
    pub instance: ash::Instance,
    pub device: ash::Device,
    pub chip: vk::PhysicalDevice,
    pub family: u32,
    pub queue: vk::Queue,
    /// The driver can be told to show pictures through the desktop in full screen too.
    pub through_desktop: bool,
    method: Method,
    /// Only for VAAPI: the same chip, seen through that.
    vaapi: Option<Buffer>,
    buffer: Buffer,
}

impl Vulkan {
    pub fn new(pane: &Pane, wish: Wish) -> Result<Self, Error> {
        match wish {
            Wish::Must(method) => Self::open(pane, method),
            Wish::Rather(method) => {
                Self::open(pane, method).or_else(|_| Self::new(pane, Wish::Automatic))
            }
            Wish::Automatic => {
                let vulkan = Self::open(pane, Method::Vulkan)?;
                // SAFETY: the chip belongs to this instance.
                let about = unsafe { vulkan.instance.get_physical_device_properties(vulkan.chip) };
                if about.vendor_id == NVIDIA || cfg!(windows) {
                    return Ok(vulkan);
                }
                // Not every computer has VAAPI.
                Ok(Self::open(pane, Method::Vaapi).unwrap_or(vulkan))
            }
        }
    }

    fn open(pane: &Pane, method: Method) -> Result<Self, Error> {
        let extensions = ash_window::enumerate_required_extensions(pane.display);
        let extensions = extensions.map_err(|e| Error::Vulkan("window system", e))?;
        // SAFETY: these are names that ash keeps forever.
        let mut names = extensions
            .iter()
            .map(|name| unsafe { CStr::from_ptr(*name) }.to_string_lossy())
            .collect::<Vec<_>>();
        let mut device_names = vec![khr::swapchain::NAME.to_string_lossy()];
        // `Screen` needs these where a driver has no `MAILBOX` mode. FFmpeg leaves out what
        // the driver does not have.
        let exclusive = ext::full_screen_exclusive::NAME;
        if cfg!(windows) {
            names.push(khr::get_surface_capabilities2::NAME.to_string_lossy());
            device_names.push(exclusive.to_string_lossy());
        }
        let options = Options::new(&[
            ("instance_extensions", &names.join("+")),
            ("device_extensions", &device_names.join("+")),
        ])?;

        let kind = ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN;
        let mut raw = ptr::null_mut();
        let vaapi = match method {
            // Pictures from the processor are drawn with Vulkan too.
            Method::Vulkan | Method::Software => {
                // SAFETY: `raw` is valid for writing, and FFmpeg only reads the options.
                let code = unsafe {
                    ff::av_hwdevice_ctx_create(&mut raw, kind, ptr::null(), options.0, 0)
                };
                check("opening Vulkan", code)?;
                None
            }
            Method::Vaapi => {
                let source = ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI;
                let mut vaapi = ptr::null_mut();
                // SAFETY: `vaapi` is valid for writing. The other arguments may be null.
                let code = unsafe {
                    ff::av_hwdevice_ctx_create(&mut vaapi, source, ptr::null(), ptr::null_mut(), 0)
                };
                check("opening VAAPI", code)?;
                let vaapi = Buffer(vaapi);
                // SAFETY: `raw` is valid for writing, and `vaapi` is an open device.
                let code = unsafe {
                    ff::av_hwdevice_ctx_create_derived_opts(&mut raw, kind, vaapi.0, options.0, 0)
                };
                check("opening Vulkan on the VAAPI chip", code)?;
                Some(vaapi)
            }
        };
        let buffer = Buffer(raw);
        // SAFETY: a Vulkan device of FFmpeg's always has this content.
        let context = unsafe {
            let device = (*buffer.0).data.cast::<ff::AVHWDeviceContext>();
            &*(*device).hwctx.cast::<ff::AVVulkanDeviceContext>()
        };

        let count = context.nb_enabled_dev_extensions as usize;
        let through_desktop = (0..count).any(|index| {
            // SAFETY: FFmpeg keeps this many names, which end with a zero, as long as
            // `buffer` lives.
            let name = unsafe { CStr::from_ptr(*context.enabled_dev_extensions.add(index)) };
            name == exclusive
        });

        // SAFETY: the Vulkan library stays loaded as long as `entry` lives, which
        // `Vulkan` and `Screen` keep.
        let entry = unsafe { ash::Entry::load() };
        let entry = entry.map_err(|_| Error::Missing("Vulkan is not installed"))?;
        let instance = vk::Instance::from_raw(context.inst as u64);
        // SAFETY: FFmpeg made this instance and device with the same library, and they
        // live as long as `buffer`.
        let (instance, device) = unsafe {
            let instance = ash::Instance::load(entry.static_fn(), instance);
            let device = vk::Device::from_raw(context.act_dev as u64);
            let device = ash::Device::load(instance.fp_v1_0(), device);
            (instance, device)
        };
        let families = context.qf.iter().take(context.nb_qf as usize);
        let family = families
            .filter(|family| family.idx >= 0)
            .find(|family| {
                vk::QueueFlags::from_raw(family.flags).contains(vk::QueueFlags::GRAPHICS)
            })
            .ok_or(Error::Missing("the graphics chip cannot draw"))?;
        let family = family.idx as u32;
        let which = vk::DeviceQueueInfo2::default()
            .flags(vk::DeviceQueueCreateFlags::from_raw(context.queue_flags))
            .queue_family_index(family);
        // SAFETY: FFmpeg made at least one queue of this family with these flags. It only
        // uses it on the thread that decodes, which is also the one that draws.
        let queue = unsafe { device.get_device_queue2(&which) };
        Ok(Self {
            chip: vk::PhysicalDevice::from_raw(context.phys_dev as u64),
            entry,
            instance,
            device,
            family,
            queue,
            through_desktop,
            method,
            vaapi,
            buffer,
        })
    }

    /// Another handle to the same open chip.
    pub fn another(&self) -> Result<Self, Error> {
        Ok(Self {
            entry: self.entry.clone(),
            instance: self.instance.clone(),
            device: self.device.clone(),
            chip: self.chip,
            family: self.family,
            queue: self.queue,
            through_desktop: self.through_desktop,
            method: self.method,
            vaapi: None,
            buffer: self.buffer.another()?,
        })
    }
}

/// Settings for FFmpeg, as pairs of text.
struct Options(*mut ff::AVDictionary);

impl Options {
    fn new(pairs: &[(&str, &str)]) -> Result<Self, Error> {
        let mut options = Self(ptr::null_mut());
        for (name, value) in pairs {
            let text = |s: &str| CString::new(s).map_err(|_| Error::Missing("a valid name"));
            let (name, value) = (text(name)?, text(value)?);
            // SAFETY: both texts end with a zero, and FFmpeg copies them.
            let code = unsafe { ff::av_dict_set(&mut options.0, name.as_ptr(), value.as_ptr(), 0) };
            check("settings", code)?;
        }
        Ok(options)
    }
}

impl Drop for Options {
    fn drop(&mut self) {
        // SAFETY: we own the dictionary.
        unsafe { ff::av_dict_free(&mut self.0) };
    }
}

/// One of FFmpeg's frames.
struct Frame(*mut ff::AVFrame);

impl Frame {
    fn new() -> Result<Self, Error> {
        // SAFETY: always allowed. The result is checked.
        let frame = unsafe { ff::av_frame_alloc() };
        if frame.is_null() {
            return Err(Error::Missing("out of memory"));
        }
        Ok(Self(frame))
    }

    fn get(&self) -> &ff::AVFrame {
        // SAFETY: valid as long as `self` lives.
        unsafe { &*self.0 }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: we own the frame.
        unsafe { ff::av_frame_free(&mut self.0) };
    }
}

/// A decoded picture, on the graphics chip or in normal memory.
pub struct Picture {
    frame: Frame,
    size: (u32, u32),
    stored: (u32, u32),
    standard: Standard,
    full_range: bool,
}

/// One plane of a picture, for drawing.
pub struct Plane {
    pub image: vk::Image,
    pub aspect: vk::ImageAspectFlags,
}

/// What has to be waited for before an image may be read, and told afterwards.
pub struct Turn {
    pub image: vk::Image,
    pub layout: vk::ImageLayout,
    pub family: u32,
    pub semaphore: vk::Semaphore,
    pub value: u64,
}

impl Picture {
    /// Width and height in pixels.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The size in memory, which can be larger.
    pub(crate) fn stored(&self) -> (u32, u32) {
        self.stored
    }

    pub(crate) fn colours(&self) -> (Standard, bool) {
        (self.standard, self.full_range)
    }

    fn vulkan(&self) -> *mut ff::AVVkFrame {
        self.frame.get().data[0].cast()
    }

    /// Whether it still has to be brought to the graphics chip, with `copy`.
    pub(crate) fn is_in_memory(&self) -> bool {
        self.frame.get().hw_frames_ctx.is_null()
    }

    /// Writes brightness, one byte for each pixel, and colour, two bytes for four pixels.
    /// Only for a picture in memory.
    pub(crate) fn copy(&self, luma: &mut [u8], chroma: &mut [u8]) {
        let about = self.frame.get();
        let (width, height) = (self.size.0 as usize, self.size.1 as usize);
        // SAFETY: `Decoder` checked that this is a 4:2:0 frame with three planes of at
        // least this size and with positive distances between the lines.
        let line = |plane: usize, y: usize, len: usize| unsafe {
            let start = about.data[plane].offset(y as isize * about.linesize[plane] as isize);
            slice::from_raw_parts(start, len)
        };
        for (y, to) in luma.chunks_exact_mut(width).take(height).enumerate() {
            to.copy_from_slice(line(0, y, width));
        }
        let (width, height) = (width.div_ceil(2), height.div_ceil(2));
        for (y, to) in chroma.chunks_exact_mut(2 * width).take(height).enumerate() {
            let (blue, red) = (line(1, y, width), line(2, y, width));
            let (pairs, _) = to.as_chunks_mut::<2>();
            for ((pair, blue), red) in pairs.iter_mut().zip(blue).zip(red) {
                *pair = [*blue, *red];
            }
        }
    }

    /// Brightness and colour. They are parts of one image or two images.
    pub(crate) fn planes(&self) -> [Plane; 2] {
        // SAFETY: `Decoder` only makes pictures with a Vulkan frame, except for those in
        // memory, which are not drawn from here.
        let images = unsafe { (*self.vulkan()).img };
        let (first, second) = (
            vk::Image::from_raw(images[0]),
            vk::Image::from_raw(images[1]),
        );
        if second == vk::Image::null() {
            [vk::ImageAspectFlags::PLANE_0, vk::ImageAspectFlags::PLANE_1].map(|aspect| Plane {
                image: first,
                aspect,
            })
        } else {
            [first, second].map(|image| Plane {
                image,
                aspect: vk::ImageAspectFlags::COLOR,
            })
        }
    }

    pub(crate) fn turns(&self) -> Vec<Turn> {
        if self.is_in_memory() {
            return Vec::new();
        }
        // SAFETY: as in `planes`. Nothing else changes the frame meanwhile, because
        // decoding and drawing happen on one thread.
        let frame = unsafe { &*self.vulkan() };
        (0..frame.img.len())
            .take_while(|i| frame.img[*i] != 0)
            .map(|i| Turn {
                image: vk::Image::from_raw(frame.img[i]),
                layout: vk::ImageLayout::from_raw(frame.layout[i]),
                family: frame.queue_family[i],
                semaphore: vk::Semaphore::from_raw(frame.sem[i]),
                value: frame.sem_value[i],
            })
            .collect()
    }

    /// Notes for FFmpeg that work was submitted which adds 1 to every semaphore, and
    /// leaves the images like this.
    pub(crate) fn drawn(&self, layout: vk::ImageLayout, family: u32) {
        if self.is_in_memory() {
            return;
        }
        // SAFETY: as in `turns`, and FFmpeg asks users of a frame to update these.
        let frame = unsafe { &mut *self.vulkan() };
        for i in (0..frame.img.len()).take_while(|i| frame.img[*i] != 0) {
            frame.layout[i] = layout.as_raw() as _;
            frame.sem_value[i] += 1;
            if frame.queue_family[i] != vk::QUEUE_FAMILY_IGNORED {
                frame.queue_family[i] = family;
            }
        }
    }
}

/// A frame that the graphics chip may still be working on.
pub struct Fed(Frame);

// SAFETY: this is the only owner of the `AVFrame`. What it points to is shared through
// FFmpeg's reference counts and pools, which may be used from any thread.
unsafe impl Send for Fed {}

/// Gives frames to the graphics chip on a thread of its own, so that the chip can start
/// with the next one while the last one is drawn.
pub struct Feeder(Decoder);

// SAFETY: nobody else has this decoder's context and packet, and it is only used through
// `&mut self`. It shares the open chip through reference counts. It is always one for
// VAAPI, whose displays may be used by several threads, and never touches the Vulkan
// queue, which belongs to the thread that draws.
unsafe impl Send for Feeder {}

impl Feeder {
    /// Takes one whole frame, under the same rules as `Player::decode`.
    pub fn feed(&mut self, frame: &[u8]) -> Result<Fed, Error> {
        self.0.feed(frame)
    }

    /// Whether the graphics chip cannot decode this video at all.
    pub fn is_refused(&self) -> bool {
        self.0.is_refused()
    }
}

pub struct Decoder {
    context: *mut ff::AVCodecContext,
    packet: *mut ff::AVPacket,
    /// Only for VAAPI: how its frames appear in Vulkan, and for which of its pools.
    seen: Option<(Buffer, *mut u8)>,
    /// Set by `choose` when the graphics chip cannot decode this video.
    refused: Box<AtomicBool>,
    vulkan: Vulkan,
}

impl Decoder {
    pub fn new(vulkan: Vulkan) -> Result<Self, Error> {
        Self::with_spare(vulkan, SPARE)
    }

    fn with_spare(vulkan: Vulkan, spare: i32) -> Result<Self, Error> {
        // SAFETY: the calls get valid pointers, and all results are checked. `Drop` frees
        // what there is if a later step fails.
        unsafe {
            let codec = ff::avcodec_find_decoder(ff::AVCodecID::AV_CODEC_ID_HEVC);
            if codec.is_null() {
                return Err(Error::Missing("this FFmpeg cannot decode HEVC"));
            }
            let decoder = Self {
                context: ff::avcodec_alloc_context3(codec),
                packet: ff::av_packet_alloc(),
                seen: None,
                refused: Box::default(),
                vulkan,
            };
            if decoder.context.is_null() || decoder.packet.is_null() {
                return Err(Error::Missing("out of memory"));
            }
            let context = &mut *decoder.context;
            context.flags |= ff::AV_CODEC_FLAG_LOW_DELAY as i32;
            if decoder.vulkan.method == Method::Software {
                let threads = thread::available_parallelism().map_or(1, usize::from);
                context.thread_count = threads.min(MAX_THREADS) as i32;
                // Together on one frame. The other way would hold back a frame for each.
                context.thread_type = ff::FF_THREAD_SLICE;
                let code = ff::avcodec_open2(decoder.context, codec, ptr::null_mut());
                check("opening the decoder", code)?;
                return Ok(decoder);
            }
            // More threads would each hold back a frame.
            context.thread_count = 1;
            context.extra_hw_frames = spare;
            let (device, choose) = match &decoder.vulkan.vaapi {
                Some(vaapi) => (vaapi, choose_vaapi as unsafe extern "C" fn(_, _) -> _),
                None => (&decoder.vulkan.buffer, choose_vulkan as _),
            };
            context.hw_device_ctx = device.another()?.into_raw();
            context.get_format = Some(choose);
            // `choose` finds it there. The box does not move as long as `decoder` lives.
            context.opaque = ptr::from_ref(&*decoder.refused).cast_mut().cast();
            let code = ff::avcodec_open2(decoder.context, codec, ptr::null_mut());
            check("opening the decoder", code)?;
            Ok(decoder)
        }
    }

    pub fn method(&self) -> Method {
        self.vulkan.method
    }

    /// Whether the graphics chip cannot decode this video at all.
    pub fn is_refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    /// A new decoder that uses the processor, for the same window.
    pub fn on_processor(&self) -> Result<Self, Error> {
        let mut vulkan = self.vulkan.another()?;
        vulkan.method = Method::Software;
        Self::new(vulkan)
    }

    /// One for another thread, which decodes from then on while this one only does
    /// `finish`. `None` if that is not possible: with Vulkan, decoding and drawing share
    /// queues, and on the processor, nothing would be left to wait for.
    pub fn feeder(&self) -> Result<Option<Feeder>, Error> {
        let Some(vaapi) = &self.vulkan.vaapi else {
            return Ok(None);
        };
        let mut vulkan = self.vulkan.another()?;
        vulkan.vaapi = Some(vaapi.another()?);
        Self::with_spare(vulkan, SPARE_AHEAD).map(|decoder| Some(Feeder(decoder)))
    }

    pub fn decode(&mut self, data: &[u8]) -> Result<Picture, Error> {
        let fed = self.feed(data)?;
        self.finish(fed)
    }

    /// Starts to decode. The graphics chip may go on after this has returned.
    fn feed(&mut self, data: &[u8]) -> Result<Fed, Error> {
        let size = i32::try_from(data.len()).map_err(|_| Error::Missing("a smaller frame"))?;
        let decoded = Frame::new()?;
        // SAFETY: `av_new_packet` makes room for `size` bytes, which are copied from a
        // slice of that size. The context and the packet live as long as `self`.
        let code = unsafe {
            check("a packet", ff::av_new_packet(self.packet, size))?;
            ptr::copy_nonoverlapping(data.as_ptr(), (*self.packet).data, data.len());
            let code = ff::avcodec_send_packet(self.context, self.packet);
            ff::av_packet_unref(self.packet);
            check("decoding", code)?;
            ff::avcodec_receive_frame(self.context, decoded.0)
        };
        // Hosts send every frame so that it can be shown at once. Without a picture,
        // something is wrong with it, and it could stay like that until a keyframe.
        if code == ff::AVERROR(ff::EAGAIN) {
            return Err(Error::Missing("there is no picture in it"));
        }
        check("decoding", code)?;
        Ok(Fed(decoded))
    }

    /// Makes a picture that can be drawn. With VAAPI, this waits for the graphics chip.
    pub fn finish(&mut self, Fed(decoded): Fed) -> Result<Picture, Error> {
        let about = decoded.get();
        let size = (about.width.max(0) as u32, about.height.max(0) as u32);
        let standard = match about.colorspace {
            ff::AVColorSpace::AVCOL_SPC_SMPTE170M | ff::AVColorSpace::AVCOL_SPC_BT470BG => {
                Standard::Bt601
            }
            ff::AVColorSpace::AVCOL_SPC_BT2020_NCL => Standard::Bt2020,
            _ => Standard::Bt709,
        };
        let full_range = about.color_range == ff::AVColorRange::AVCOL_RANGE_JPEG;
        let frame = match self.method() {
            Method::Vulkan => decoded,
            Method::Software => {
                let about = decoded.get();
                let known = [
                    ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32,
                    ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32,
                ];
                if !known.contains(&about.format) {
                    return Err(Error::Missing(ONLY));
                }
                let planes = about.data.iter().zip(&about.linesize).take(3);
                let good = |(data, line): (&*mut u8, &i32)| !data.is_null() && *line > 0;
                if size.0 == 0 || size.1 == 0 || !planes.into_iter().all(good) {
                    return Err(Error::Missing("the decoder made an empty picture"));
                }
                return Ok(Picture {
                    frame: decoded,
                    size,
                    stored: size,
                    standard,
                    full_range,
                });
            }
            Method::Vaapi => self.share(&decoded)?,
        };
        let about = frame.get();
        if about.format != ff::AVPixelFormat::AV_PIX_FMT_VULKAN as i32
            || about.data[0].is_null()
            || about.hw_frames_ctx.is_null()
        {
            return Err(Error::Missing("the decoder did not use the graphics chip"));
        }
        // SAFETY: frames on a chip always belong to a pool with this content.
        let pool = unsafe { &*(*about.hw_frames_ctx).data.cast::<ff::AVHWFramesContext>() };
        // Others have more planes or bits, and would be drawn wrong.
        if pool.sw_format != ff::AVPixelFormat::AV_PIX_FMT_NV12 {
            return Err(Error::Missing(ONLY));
        }
        let pool = (pool.width.max(1) as u32, pool.height.max(1) as u32);
        Ok(Picture {
            stored: stored(self.method(), size, pool),
            frame,
            size,
            standard,
            full_range,
        })
    }

    /// Makes a VAAPI frame visible in Vulkan. The picture itself is not copied.
    fn share(&mut self, decoded: &Frame) -> Result<Frame, Error> {
        let source = decoded.get().hw_frames_ctx;
        if source.is_null() {
            return Err(Error::Missing("the decoder did not use the graphics chip"));
        }
        let format = ff::AVPixelFormat::AV_PIX_FMT_VULKAN;
        let read = ff::AV_HWFRAME_MAP_READ as i32;
        // SAFETY: `source` is not null, and everything else belongs to `self` or was just
        // made. The pool is only made again when the decoder has a new one of its own,
        // such as after a change of size. `seen` holds a reference to the old one until
        // then, so that a new one cannot have the same address.
        unsafe {
            let pool = (*source).data;
            if self.seen.as_ref().is_none_or(|(_, of)| *of != pool) {
                let mut raw = ptr::null_mut();
                let code = ff::av_hwframe_ctx_create_derived(
                    &mut raw,
                    format,
                    self.vulkan.buffer.0,
                    source,
                    read,
                );
                check("sharing frames with Vulkan", code)?;
                self.seen = Some((Buffer(raw), pool));
            }
            let frame = Frame::new()?;
            if let Some((frames, _)) = &self.seen {
                (*frame.0).format = format as i32;
                (*frame.0).hw_frames_ctx = frames.another()?.into_raw();
            }
            let code = ff::av_hwframe_map(frame.0, decoded.0, read);
            check("sharing a frame with Vulkan", code)?;
            Ok(frame)
        }
    }
}

/// The size of the images of a picture on the graphics chip. `pool` is what the decoder
/// asked for, which is rounded up to whole blocks.
fn stored(method: Method, size: (u32, u32), pool: (u32, u32)) -> (u32, u32) {
    match method {
        // FFmpeg makes the shared images as large as the picture
        // (`vulkan_map_from_drm_frame_desc` in its `hwcontext_vulkan.c`).
        Method::Vaapi => size,
        Method::Vulkan | Method::Software => pool,
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: we own both, and null is allowed.
        unsafe {
            ff::av_packet_free(&mut self.packet);
            ff::avcodec_free_context(&mut self.context);
        }
    }
}

unsafe extern "C" fn choose_vulkan(
    context: *mut ff::AVCodecContext,
    offered: *const ff::AVPixelFormat,
) -> ff::AVPixelFormat {
    // SAFETY: FFmpeg calls this with the context of a `Decoder`, and a list that ends with
    // `AV_PIX_FMT_NONE`.
    unsafe { choose(context, offered, ff::AVPixelFormat::AV_PIX_FMT_VULKAN) }
}

unsafe extern "C" fn choose_vaapi(
    context: *mut ff::AVCodecContext,
    offered: *const ff::AVPixelFormat,
) -> ff::AVPixelFormat {
    // SAFETY: as in `choose_vulkan`.
    unsafe { choose(context, offered, ff::AVPixelFormat::AV_PIX_FMT_VAAPI) }
}

/// Decoding fails if the chip cannot do it, instead of using the processor silently. Then
/// `Player` decides what to do.
///
/// # Safety
///
/// `offered` must be a list that ends with `AV_PIX_FMT_NONE`, and `context` must belong to
/// a `Decoder` that uses the graphics chip.
unsafe fn choose(
    context: *mut ff::AVCodecContext,
    mut offered: *const ff::AVPixelFormat,
    wanted: ff::AVPixelFormat,
) -> ff::AVPixelFormat {
    // SAFETY: the caller promises that the list has an end. `Decoder::new` has put a
    // reference to `refused` into the context.
    unsafe {
        while *offered != ff::AVPixelFormat::AV_PIX_FMT_NONE {
            if *offered == wanted {
                return wanted;
            }
            offered = offered.add(1);
        }
        if let Some(refused) = (*context).opaque.cast::<AtomicBool>().as_ref() {
            refused.store(true, Ordering::Relaxed);
        }
    }
    ff::AVPixelFormat::AV_PIX_FMT_NONE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_picture_has_no_lines_to_leave_out() {
        // 1200 lines are 75 blocks of 16, but the decoder may ask for whole blocks of 64.
        let (size, pool) = ((1920, 1200), (1920, 1216));
        assert_eq!(stored(Method::Vaapi, size, pool), size);
        assert_eq!(stored(Method::Vulkan, size, pool), pool);
    }
}
