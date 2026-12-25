//! The NVENC session: settings, input and output.

use std::{
    ffi::{CStr, c_void},
    ptr, slice,
};

use flow_core::encode::EncoderConfig;
use libloading::Library;

use super::{Error, ffi::*};

/// `NVENC_INFINITE_GOPLENGTH`: key frames only when asked for.
const NO_KEY_FRAMES: u32 = 0xffff_ffff;

/// `NV_ENC_SPLIT_THREE_FORCED_MODE`: three encoders, or as many as the card has.
const THREE_ENCODERS: u32 = 3;
/// `NV_ENC_SPLIT_DISABLE_MODE`.
const ONE_ENCODER: u32 = 15;

/// The image that a session encodes, over and over. Its content changes, but not
/// its place or its size.
pub struct Input {
    pub device_type: NV_ENC_DEVICE_TYPE,
    /// The CUDA context or Direct3D device that the image belongs to.
    pub device: *mut c_void,
    pub resource_type: NV_ENC_INPUT_RESOURCE_TYPE,
    pub resource: *mut c_void,
    pub format: NV_ENC_BUFFER_FORMAT,
    pub width: u32,
    pub height: u32,
    /// Bytes per row, or 0 for a texture.
    pub pitch: u32,
}

pub struct Session {
    api: NV_ENCODE_API_FUNCTION_LIST,
    encoder: *mut c_void,
    registered: NV_ENC_REGISTERED_PTR,
    output: NV_ENC_OUTPUT_PTR,
    input: Input,
    settings: NV_ENC_CONFIG,
    /// Its pointer to the settings is only set during a call.
    parameters: NV_ENC_INITIALIZE_PARAMS,
    frames: u32,
    data: Vec<u8>,
    // Last, so that the code stays loaded while the driver is shut down.
    _library: Library,
}

/// Calls a function from the driver's table.
macro_rules! call {
    ($api:expr, $name:ident ( $($arg:expr),* $(,)? )) => {
        ($api.$name.ok_or_else(|| Error::Missing(stringify!($name).into()))?)($($arg),*)
    };
}

impl Session {
    /// Starts an encoder for `input`.
    ///
    /// # Safety
    ///
    /// Device and resource must be valid, match the types and the size given with
    /// them, and outlive the session.
    pub unsafe fn new(input: Input, config: EncoderConfig) -> Result<Self, Error> {
        let library = driver_library().map_err(|e| Error::Missing(e.to_string()))?;
        let missing = |e: libloading::Error| Error::Missing(e.to_string());
        let mut api = NV_ENCODE_API_FUNCTION_LIST {
            version: FLOW_NV_ENCODE_API_FUNCTION_LIST_VER,
            ..Default::default()
        };
        // SAFETY: the types belong to the names, as paired in dynlink_loader.h, and
        // the pointers are valid.
        unsafe {
            let newest = library
                .get::<tNvEncodeAPIGetMaxSupportedVersion>(b"NvEncodeAPIGetMaxSupportedVersion\0")
                .map_err(missing)?;
            let create = library
                .get::<tNvEncodeAPICreateInstance>(b"NvEncodeAPICreateInstance\0")
                .map_err(missing)?;
            let (Some(newest), Some(create)) = (*newest, *create) else {
                return Err(Error::Missing("NVENC".into()));
            };
            // The driver counts as major * 16 + minor, the header differently.
            let mut supported = 0;
            let ours = (FLOW_NVENCAPI_VERSION & 0xff) << 4 | FLOW_NVENCAPI_VERSION >> 24;
            if newest(&mut supported) != NV_ENC_SUCCESS || supported < ours {
                return Err(Error::OldDriver);
            }
            if create(&mut api) != NV_ENC_SUCCESS {
                return Err(Error::Missing("NVENC functions".into()));
            }
        }
        // From here on, `Drop` cleans up after an error.
        let mut session = Self {
            api,
            encoder: ptr::null_mut(),
            registered: ptr::null_mut(),
            output: ptr::null_mut(),
            input,
            settings: NV_ENC_CONFIG::default(),
            parameters: NV_ENC_INITIALIZE_PARAMS::default(),
            frames: 0,
            data: Vec::new(),
            _library: library,
        };
        session.open()?;
        session.configure(config)?;
        session.create_buffers()?;
        Ok(session)
    }

    fn open(&mut self) -> Result<(), Error> {
        let mut open = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
            version: FLOW_NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER,
            deviceType: self.input.device_type,
            device: self.input.device,
            apiVersion: FLOW_NVENCAPI_VERSION,
            ..Default::default()
        };
        // SAFETY: the caller of `new` promised a valid device. Both pointers are too.
        let status = unsafe {
            call!(
                self.api,
                nvEncOpenEncodeSessionEx(&mut open, &mut self.encoder)
            )
        };
        self.check("start", status)
    }

    fn configure(&mut self, config: EncoderConfig) -> Result<(), Error> {
        let (codec, preset) = (NV_ENC_CODEC_HEVC_GUID, NV_ENC_PRESET_P3_GUID);
        let tuning = NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;
        let mut defaults = NV_ENC_PRESET_CONFIG {
            version: FLOW_NV_ENC_PRESET_CONFIG_VER,
            presetCfg: NV_ENC_CONFIG {
                version: FLOW_NV_ENC_CONFIG_VER,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: the session is open and the pointer is valid.
        let status = unsafe {
            call!(
                self.api,
                nvEncGetEncodePresetConfigEx(self.encoder, codec, preset, tuning, &mut defaults)
            )
        };
        self.check("read its default settings", status)?;

        let refresh = config.mode.refresh_hz();
        let mut settings = defaults.presetCfg;
        settings.profileGUID = NV_ENC_HEVC_PROFILE_MAIN_GUID;
        settings.gopLength = NO_KEY_FRAMES;
        // Every frame refers only to earlier ones: no B-frames.
        settings.frameIntervalP = 1;
        settings.rcParams.rateControlMode = NV_ENC_PARAMS_RC_CBR;
        settings.rcParams.averageBitRate = config.bits_per_second;
        // SAFETY: the codec is HEVC, so this is the member the driver filled in.
        let hevc = unsafe { &mut settings.encodeCodecConfig.hevcConfig };
        hevc.idrPeriod = NO_KEY_FRAMES;
        hevc.set_repeatSPSPPS(1);
        let video = &mut hevc.hevcVUIParameters;
        // NVENC turns RGB into BT.601 with limited range. Players have to know, or
        // they show slightly wrong colours.
        video.videoSignalTypePresentFlag = 1;
        video.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
        video.videoFullRangeFlag = 0;
        video.colourDescriptionPresentFlag = 1;
        video.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
        video.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SRGB;
        video.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS_SMPTE170M;
        // The frame rate is left to the driver, which takes it from the parameters
        // below. Driver 577.12 on Windows swaps the two numbers if they are set here.

        let (width, height) = (self.input.width, self.input.height);
        self.settings = settings;
        self.parameters = NV_ENC_INITIALIZE_PARAMS {
            version: FLOW_NV_ENC_INITIALIZE_PARAMS_VER,
            encodeGUID: codec,
            presetGUID: preset,
            encodeWidth: width,
            encodeHeight: height,
            darWidth: width,
            darHeight: height,
            frameRateNum: refresh,
            frameRateDen: 1,
            enablePTD: 1,
            tuningInfo: tuning,
            ..Default::default()
        };
        self.parameters.set_splitEncodeMode(strips(width, height));
        let mut parameters = NV_ENC_INITIALIZE_PARAMS {
            encodeConfig: &mut self.settings,
            ..self.parameters
        };
        // SAFETY: the settings live until the call returns, and the driver copies them.
        let status = unsafe {
            call!(
                self.api,
                nvEncInitializeEncoder(self.encoder, &mut parameters)
            )
        };
        self.check("use these settings", status)
    }

    /// Changes the bitrate from the next frame on. The stream goes on without a new key
    /// frame.
    pub fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), Error> {
        self.settings.rcParams.averageBitRate = bits_per_second;
        let mut change = NV_ENC_RECONFIGURE_PARAMS {
            version: FLOW_NV_ENC_RECONFIGURE_PARAMS_VER,
            reInitEncodeParams: NV_ENC_INITIALIZE_PARAMS {
                encodeConfig: &mut self.settings,
                ..self.parameters
            },
            ..Default::default()
        };
        // SAFETY: the session is set up, and both structs live until the call returns.
        let status = unsafe { call!(self.api, nvEncReconfigureEncoder(self.encoder, &mut change)) };
        self.check("change the bitrate", status)
    }

    fn create_buffers(&mut self) -> Result<(), Error> {
        let mut input = NV_ENC_REGISTER_RESOURCE {
            version: FLOW_NV_ENC_REGISTER_RESOURCE_VER,
            resourceType: self.input.resource_type,
            width: self.input.width,
            height: self.input.height,
            pitch: self.input.pitch,
            resourceToRegister: self.input.resource,
            bufferFormat: self.input.format,
            bufferUsage: NV_ENC_INPUT_IMAGE,
            ..Default::default()
        };
        // SAFETY: the caller of `new` promised a valid resource that outlives us.
        let status = unsafe { call!(self.api, nvEncRegisterResource(self.encoder, &mut input)) };
        self.check("use the input image", status)?;
        self.registered = input.registeredResource;

        let mut output = NV_ENC_CREATE_BITSTREAM_BUFFER {
            version: FLOW_NV_ENC_CREATE_BITSTREAM_BUFFER_VER,
            ..Default::default()
        };
        // SAFETY: the session is open and the pointer is valid.
        let status = unsafe {
            call!(
                self.api,
                nvEncCreateBitstreamBuffer(self.encoder, &mut output)
            )
        };
        self.check("allocate its output", status)?;
        self.output = output.bitstreamBuffer;
        Ok(())
    }

    /// Encodes what is in the memory now. Returns the data, and whether it is a
    /// key frame.
    pub fn encode(&mut self, force_key: bool) -> Result<(&[u8], bool), Error> {
        let mut map = NV_ENC_MAP_INPUT_RESOURCE {
            version: FLOW_NV_ENC_MAP_INPUT_RESOURCE_VER,
            registeredResource: self.registered,
            ..Default::default()
        };
        // SAFETY: the input is registered and not mapped.
        let status = unsafe { call!(self.api, nvEncMapInputResource(self.encoder, &mut map)) };
        self.check("read the image", status)?;

        let mut picture = NV_ENC_PIC_PARAMS {
            version: FLOW_NV_ENC_PIC_PARAMS_VER,
            inputWidth: self.input.width,
            inputHeight: self.input.height,
            inputPitch: self.input.pitch,
            encodePicFlags: if force_key {
                NV_ENC_PIC_FLAG_FORCEIDR
            } else {
                0
            },
            frameIdx: self.frames,
            inputTimeStamp: u64::from(self.frames),
            inputBuffer: map.mappedResource,
            bufferFmt: map.mappedBufferFmt,
            outputBitstream: self.output,
            pictureStruct: NV_ENC_PIC_STRUCT_FRAME,
            ..Default::default()
        };
        self.frames = self.frames.wrapping_add(1);
        // SAFETY: input and output belong to this session and are not in use.
        let status = unsafe { call!(self.api, nvEncEncodePicture(self.encoder, &mut picture)) };
        self.check("encode the image", status)?;

        let mut lock = NV_ENC_LOCK_BITSTREAM {
            version: FLOW_NV_ENC_LOCK_BITSTREAM_VER,
            outputBitstream: self.output,
            ..Default::default()
        };
        // SAFETY: a picture was just sent. This waits until it is encoded.
        let status = unsafe { call!(self.api, nvEncLockBitstream(self.encoder, &mut lock)) };
        self.check("finish the frame", status)?;
        self.data.clear();
        if !lock.bitstreamBufferPtr.is_null() {
            let (start, length) = (lock.bitstreamBufferPtr, lock.bitstreamSizeInBytes);
            // SAFETY: the driver guarantees this many bytes until the unlock below.
            let bytes = unsafe { slice::from_raw_parts(start.cast::<u8>(), length as usize) };
            self.data.extend_from_slice(bytes);
        }
        // SAFETY: both were locked or mapped above, and the data was copied.
        let (unlocked, unmapped) = unsafe {
            (
                call!(self.api, nvEncUnlockBitstream(self.encoder, self.output)),
                call!(
                    self.api,
                    nvEncUnmapInputResource(self.encoder, map.mappedResource)
                ),
            )
        };
        self.check("release its output", unlocked)?;
        self.check("release the image", unmapped)?;
        Ok((&self.data, lock.pictureType == NV_ENC_PIC_TYPE_IDR))
    }

    fn check(&self, what: &'static str, status: NVENCSTATUS) -> Result<(), Error> {
        if status == NV_ENC_SUCCESS {
            return Ok(());
        }
        let mut why = format!("error {status}");
        if let (Some(last_error), false) =
            (self.api.nvEncGetLastErrorString, self.encoder.is_null())
        {
            // SAFETY: the session is open. The text is valid until the next call.
            let text = unsafe {
                let text = last_error(self.encoder);
                (!text.is_null()).then(|| CStr::from_ptr(text).to_string_lossy().into_owned())
            };
            if let Some(text) = text.filter(|t| !t.is_empty()) {
                why = format!("{why}, {text}");
            }
        }
        Err(Error::Nvenc(what, why))
    }
}

#[cfg(target_os = "linux")]
fn driver_library() -> Result<Library, libloading::Error> {
    // SAFETY: loading the driver's library runs only its own start-up code.
    unsafe { Library::new("libnvidia-encode.so.1") }
}

#[cfg(windows)]
fn driver_library() -> Result<Library, libloading::Error> {
    use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library as WindowsLibrary};
    // Only from the system folder: this program can run as administrator, and
    // anyone could have put a file with this name next to it.
    // SAFETY: loading the driver's library runs only its own start-up code.
    let library = unsafe {
        WindowsLibrary::load_with_flags("nvEncodeAPI64.dll", LOAD_LIBRARY_SEARCH_SYSTEM32)
    };
    library.map(Library::from)
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.encoder.is_null() {
            return;
        }
        // SAFETY: everything belongs to this session and is not used after this.
        // Errors change nothing at this point.
        unsafe {
            if let (Some(unregister), false) =
                (self.api.nvEncUnregisterResource, self.registered.is_null())
            {
                unregister(self.encoder, self.registered);
            }
            if let (Some(destroy), false) =
                (self.api.nvEncDestroyBitstreamBuffer, self.output.is_null())
            {
                destroy(self.encoder, self.output);
            }
            if let Some(destroy) = self.api.nvEncDestroyEncoder {
                destroy(self.encoder);
            }
        }
    }
}

/// How many encoders of the card share one picture. On an RTX 5090 at 5120x1440, three of
/// them need 2.9 ms instead of 7.1. The quality is nearly the same, but smaller pictures
/// are fast enough with one, and leave the others to other programs.
///
/// By itself, the driver does this only from a height of 2112 on. Cards with fewer
/// encoders use those that they have.
fn strips(width: u32, height: u32) -> u32 {
    const SMALL: u32 = 1920 * 1200;
    if width * height > SMALL {
        THREE_ENCODERS
    } else {
        ONE_ENCODER
    }
}
