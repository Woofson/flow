//! One encoder in AMD's driver.

use std::{
    ffi::c_void,
    ptr::{self, NonNull},
    thread,
    time::{Duration, Instant},
};

use flow_core::encode::EncoderConfig;
use libloading::{
    Library,
    os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library as WindowsLibrary},
};
use windows::{
    Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D},
    core::Interface,
};

use super::{Error, ffi::*};

/// How long a picture may take. Normally it is a few milliseconds.
const PATIENCE: Duration = Duration::from_secs(2);
/// How long the driver itself waits for a picture, in milliseconds.
const WAIT: i64 = 50;
/// Room for the encoder, in percent of an average picture. Measured on Linux with the same
/// maker's cards, see `docs/adr/0004`.
const SPARE_PERCENT: u32 = 75;
/// What the driver counts time in, from `core/Platform.h`.
const SECOND: i64 = 10_000_000;
/// From `core/Buffer.h`.
const BUFFER: AMFGuid = AMFGuid {
    data1: 0xb04b_7248,
    data2: 0xb6f0,
    data3: 0x4321,
    data41: 0xb6,
    data42: 0x91,
    data43: 0xba,
    data44: 0xa4,
    data45: 0x74,
    data46: 0x0f,
    data47: 0x9f,
    data48: 0xcb,
};

/// Calls a function from an object's table. The object has to be valid.
macro_rules! call {
    ($object:expr, $name:ident ( $($arg:expr),* )) => {{
        let object = $object;
        // The driver fills in every function, as the headers say.
        match (*(*object).pVtbl).$name {
            Some(function) => function(object $(, $arg)*),
            None => return Err(Error::Missing(stringify!($name).into())),
        }
    }};
}

/// An object of the driver that counts who uses it.
trait Object {
    /// # Safety
    ///
    /// The object has to be valid, and must not be used through this pointer again.
    unsafe fn release(this: *mut Self);
}

macro_rules! objects {
    ($($type:ty),*) => { $(impl Object for $type {
        unsafe fn release(this: *mut Self) {
            // SAFETY: the caller promised that it is valid.
            unsafe {
                if let Some(release) = (*(*this).pVtbl).Release {
                    release(this);
                }
            }
        }
    })* };
}
objects!(AMFContext, AMFComponent, AMFSurface, AMFData, AMFBuffer);

/// Our share of an object. Dropping it gives it back.
struct Held<T: Object>(NonNull<T>);

impl<T: Object> Held<T> {
    /// # Safety
    ///
    /// `object` is null, or valid and ours to give back.
    unsafe fn new(object: *mut T) -> Option<Self> {
        NonNull::new(object).map(Self)
    }

    fn get(&self) -> *mut T {
        self.0.as_ptr()
    }
}

impl<T: Object> Drop for Held<T> {
    fn drop(&mut self) {
        // SAFETY: it is valid and ours, as `new` demands.
        unsafe { T::release(self.0.as_ptr()) }
    }
}

pub struct Session {
    // Dropped from top to bottom: each needs the next one.
    encoder: Held<AMFComponent>,
    context: Held<AMFContext>,
    _library: Library,
    version: u64,
    hz: u32,
    bits_per_second: u32,
    /// The next one is the first.
    first: bool,
    number: i64,
    data: Vec<u8>,
}

impl Session {
    pub fn new(device: &ID3D11Device, config: EncoderConfig) -> Result<Self, Error> {
        let missing = |e: libloading::Error| Error::Missing(e.to_string());
        // Only from the system folder: a file with this name next to our program is not it.
        // SAFETY: loading the driver's library runs only its own start-up code.
        let library =
            unsafe { WindowsLibrary::load_with_flags("amfrt64.dll", LOAD_LIBRARY_SEARCH_SYSTEM32) };
        let library = Library::from(library.map_err(missing)?);
        let (mut version, mut factory) = (0, ptr::null_mut());
        // SAFETY: these are the types of the functions in `core/Factory.h`, and the places for
        // the results are valid.
        unsafe {
            let ask = library.get::<AMFQueryVersion_Fn>(b"AMFQueryVersion\0");
            let none = || Error::Missing("AMFQueryVersion".into());
            check(
                "tell its version",
                ask.map_err(missing)?.ok_or_else(none)?(&mut version),
            )?;
            let start = library.get::<AMFInit_Fn>(b"AMFInit\0").map_err(missing)?;
            let start = start.ok_or_else(|| Error::Missing("AMFInit".into()))?;
            // An older driver gets its own version: we use nothing that is new.
            check("start", start(FLOW_AMF_VERSION.min(version), &mut factory))?;
        }
        if factory.is_null() {
            return Err(Error::Missing("the start of AMF".into()));
        }

        let mut context = ptr::null_mut();
        // SAFETY: the factory belongs to the library, which stays loaded.
        let result = unsafe { call!(factory, CreateContext(&mut context)) };
        // SAFETY: it is null or a new object.
        let context = unsafe { Held::new(context) };
        check("make a context", result)?;
        let context = context.ok_or_else(|| Error::Missing("a context".into()))?;
        // SAFETY: the context is valid, and keeps the device alive by itself.
        check("use the graphics card", unsafe {
            call!(context.get(), InitDX11(device.as_raw(), AMF_DX11_0))
        })?;

        let mut encoder = ptr::null_mut();
        let name = wide(AMFVideoEncoder_HEVC);
        // SAFETY: all are valid, and the name ends in a zero.
        let result = unsafe {
            call!(
                factory,
                CreateComponent(context.get(), name.as_ptr(), &mut encoder)
            )
        };
        // SAFETY: it is null or a new object.
        let encoder = unsafe { Held::new(encoder) };
        check("make an encoder for HEVC", result)?;
        let encoder = encoder.ok_or_else(|| Error::Missing("an encoder for HEVC".into()))?;

        let mut this = Self {
            encoder,
            context,
            _library: library,
            version,
            hz: config.mode.refresh_hz(),
            bits_per_second: config.bits_per_second,
            first: true,
            number: 0,
            data: Vec::new(),
        };
        this.prepare()?;
        let (width, height) = (config.mode.width() as i32, config.mode.height() as i32);
        // SAFETY: the encoder is valid.
        check("start the encoder", unsafe {
            call!(this.encoder.get(), Init(AMF_SURFACE_BGRA, width, height))
        })?;
        Ok(this)
    }

    /// As of the driver that is installed.
    pub fn version(&self) -> (u16, u16, u16) {
        let part = |shift: u32| (self.version >> shift) as u16;
        (part(48), part(32), part(16))
    }

    fn prepare(&mut self) -> Result<(), Error> {
        let number = |n: i32| whole(n.into());
        let rate = AMFRate {
            num: self.hz,
            den: 1,
        };
        // The first one sets all others, so it has to be the first.
        self.set(
            AMF_VIDEO_ENCODER_HEVC_USAGE,
            number(AMF_VIDEO_ENCODER_HEVC_USAGE_ULTRA_LOW_LATENCY as i32),
        )?;
        for (name, value) in [
            (
                AMF_VIDEO_ENCODER_HEVC_FRAMERATE,
                AMFVariantStruct {
                    type_: AMF_VARIANT_RATE,
                    __bindgen_anon_1: AMFVariantStruct__bindgen_ty_1 { rateValue: rate },
                },
            ),
            // Key frames come only when asked for.
            (AMF_VIDEO_ENCODER_HEVC_GOP_SIZE, number(0)),
            (
                AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD,
                number(AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_CBR),
            ),
            (AMF_VIDEO_ENCODER_HEVC_ENFORCE_HRD, yes(true)),
            // A still picture needs less, and nobody gains from sending zeros.
            (AMF_VIDEO_ENCODER_HEVC_FILLER_DATA_ENABLE, yes(false)),
            // Every image has to come out as a picture.
            (
                AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_SKIP_FRAME_ENABLE,
                yes(false),
            ),
            // What we send in is a desktop. What comes out says which colours it has.
            (AMF_VIDEO_ENCODER_HEVC_INPUT_FULL_RANGE_COLOR, yes(true)),
            (AMF_VIDEO_ENCODER_HEVC_OUTPUT_FULL_RANGE_COLOR, yes(false)),
            (
                AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PROFILE,
                number(AMF_VIDEO_CONVERTER_COLOR_PROFILE_709),
            ),
            (
                AMF_VIDEO_ENCODER_HEVC_OUTPUT_TRANSFER_CHARACTERISTIC,
                number(AMF_COLOR_TRANSFER_CHARACTERISTIC_BT709 as i32),
            ),
            (
                AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PRIMARIES,
                number(AMF_COLOR_PRIMARIES_BT709 as i32),
            ),
        ] {
            self.set(name, value)?;
        }
        // Older drivers do not know it. We look again and again then.
        let _ = self.set(AMF_VIDEO_ENCODER_HEVC_QUERY_TIMEOUT, whole(WAIT));
        self.set_bitrate(self.bits_per_second)
    }

    /// Counts from the next picture on, and needs no new key frame.
    pub fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), Error> {
        self.bits_per_second = bits_per_second;
        let bits = whole(bits_per_second.into());
        let spare = (bits_per_second / self.hz.max(1) / 100 * SPARE_PERCENT).max(1);
        self.set(AMF_VIDEO_ENCODER_HEVC_TARGET_BITRATE, bits)?;
        self.set(AMF_VIDEO_ENCODER_HEVC_PEAK_BITRATE, bits)?;
        self.set(AMF_VIDEO_ENCODER_HEVC_VBV_BUFFER_SIZE, whole(spare.into()))
    }

    fn set(&self, name: &str, value: AMFVariantStruct) -> Result<(), Error> {
        let text = wide(name);
        // SAFETY: the encoder is valid, the name ends in a zero, and the value is copied.
        let result = unsafe { call!(self.encoder.get(), SetProperty(text.as_ptr(), value)) };
        check(&format!("set {name}"), result)
    }

    /// Encodes what is in the texture. Returns the data, and whether it is a key frame.
    pub fn encode(
        &mut self,
        texture: &ID3D11Texture2D,
        force_key: bool,
    ) -> Result<(&[u8], bool), Error> {
        let picture = self.picture(texture, force_key || self.first)?;
        // SAFETY: both are valid. Each kind of data begins with the same functions.
        check("take a picture", unsafe {
            call!(self.encoder.get(), SubmitInput(picture.get().cast()))
        })?;
        let data = self.wait()?;
        let key = self.read(&data)?;
        self.first = false;
        Ok((&self.data, key))
    }

    fn picture(&mut self, texture: &ID3D11Texture2D, key: bool) -> Result<Held<AMFSurface>, Error> {
        let mut picture = ptr::null_mut();
        // SAFETY: the texture is valid and belongs to the same device. Nobody watches the
        // picture, which is allowed.
        let result = unsafe {
            call!(
                self.context.get(),
                CreateSurfaceFromDX11Native(texture.as_raw(), &mut picture, ptr::null_mut())
            )
        };
        // SAFETY: it is null or a new object.
        let picture = unsafe { Held::new(picture) };
        check("use a picture", result)?;
        let picture = picture.ok_or_else(|| Error::Missing("a picture".into()))?;
        let at = self.number * SECOND / i64::from(self.hz.max(1));
        self.number += 1;
        // SAFETY: the picture is valid.
        unsafe { call!(picture.get(), SetPts(at)) };
        if key {
            let kind = AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_IDR;
            for (name, value) in [
                (
                    AMF_VIDEO_ENCODER_HEVC_FORCE_PICTURE_TYPE,
                    whole(kind.into()),
                ),
                (AMF_VIDEO_ENCODER_HEVC_INSERT_HEADER, yes(true)),
            ] {
                let text = wide(name);
                // SAFETY: the picture is valid, the name ends in a zero, and the value is
                // copied.
                let result = unsafe { call!(picture.get(), SetProperty(text.as_ptr(), value)) };
                check("ask for a key frame", result)?;
            }
        }
        Ok(picture)
    }

    fn wait(&self) -> Result<Held<AMFData>, Error> {
        let start = Instant::now();
        while start.elapsed() < PATIENCE {
            let mut data = ptr::null_mut();
            // SAFETY: the encoder and the place for the result are valid.
            let result = unsafe { call!(self.encoder.get(), QueryOutput(&mut data)) };
            // SAFETY: it is null or a new object.
            let data = unsafe { Held::new(data) };
            match (result, data) {
                (AMF_OK, Some(data)) => return Ok(data),
                (AMF_OK | AMF_REPEAT, _) => thread::sleep(Duration::from_micros(100)),
                (error, _) => check("encode a picture", error)?,
            }
        }
        Err(Error::TimedOut)
    }

    /// Copies the data to ours. Returns whether it is a key frame.
    fn read(&mut self, data: &Held<AMFData>) -> Result<bool, Error> {
        let mut buffer: *mut c_void = ptr::null_mut();
        // SAFETY: the data, the number and the place for the result are valid.
        let result = unsafe { call!(data.get(), QueryInterface(&BUFFER, &mut buffer)) };
        // SAFETY: it is null, or a buffer that we have to give back.
        let buffer = unsafe { Held::new(buffer.cast::<AMFBuffer>()) };
        check("hand out a picture", result)?;
        let buffer = buffer.ok_or_else(|| Error::Missing("the encoded picture".into()))?;

        let mut kind = whole(-1);
        let name = wide(AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE);
        // SAFETY: the buffer is valid, the name ends in a zero, and `kind` is valid for writing.
        let result = unsafe { call!(buffer.get(), GetProperty(name.as_ptr(), &mut kind)) };
        check("tell what kind of picture it made", result)?;
        // SAFETY: the type says that it is a whole number.
        let key = kind.type_ == AMF_VARIANT_INT64
            && unsafe { kind.__bindgen_anon_1.int64Value }
                == i64::from(AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE_IDR);

        // SAFETY: the buffer is valid.
        let (bytes, size) = unsafe {
            (
                call!(buffer.get(), GetNative()),
                call!(buffer.get(), GetSize()),
            )
        };
        self.data.clear();
        if bytes.is_null() || size == 0 {
            return Err(Error::Missing("the data of a picture".into()));
        }
        // SAFETY: the driver says that so many bytes are there, and they stay until the buffer
        // is given back, after this.
        let bytes = unsafe { std::slice::from_raw_parts(bytes.cast::<u8>(), size) };
        self.data.extend_from_slice(bytes);
        Ok(key)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The encoder first, then the context. Both are given back after this.
        // SAFETY: both are valid.
        unsafe {
            let encoder = self.encoder.get();
            if let Some(end) = (*(*encoder).pVtbl).Terminate {
                end(encoder);
            }
            let context = self.context.get();
            if let Some(end) = (*(*context).pVtbl).Terminate {
                end(context);
            }
        }
    }
}

fn whole(value: i64) -> AMFVariantStruct {
    AMFVariantStruct {
        type_: AMF_VARIANT_INT64,
        __bindgen_anon_1: AMFVariantStruct__bindgen_ty_1 { int64Value: value },
    }
}

fn yes(value: bool) -> AMFVariantStruct {
    AMFVariantStruct {
        type_: AMF_VARIANT_BOOL,
        __bindgen_anon_1: AMFVariantStruct__bindgen_ty_1 {
            boolValue: value.into(),
        },
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn check(what: &str, result: AMF_RESULT) -> Result<(), Error> {
    match result {
        AMF_OK => Ok(()),
        error => Err(Error::Driver(what.into(), error)),
    }
}
