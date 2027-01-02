//! One stream: the settings, the images in the card's memory, and each picture.

use std::{
    fs::File,
    io::{Seek, SeekFrom},
    os::fd::AsRawFd,
    rc::Rc,
    sync::Arc,
};

use flow_core::encode::EncoderConfig;
use flow_platform_linux::capture::DmaBuf;

use super::{
    Error,
    display::{Display, Misc, Orders},
    ffi::*,
    headers::{FOLLOWING, KEY, Level, START_QP, Stream, Tools},
};

/// `DRM_FORMAT_XRGB8888`, spelled `XR24`.
const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
const NONE: VAGenericID = FLOW_VA_INVALID_ID;
const PROFILE: VAProfile = VAProfileHEVCMain;
/// More than a capture ever has. When it is started again, its buffers are new ones.
const MAX_IMPORTS: usize = 8;
/// How much the encoder may be off for a moment, in percent of an average picture. Measured on
/// a Radeon 680M with pictures that change completely: from 100 on, it sends a quarter more than
/// it should, all the time. With less, the first pictures after a change look worse.
const SPARE_PERCENT: u32 = 75;
/// Intel's driver fills only four fifths of it. Measured on an Arc A310: with 75, it sends 60
/// percent of what it may, with 100, it sends 80.
const SPARE_PERCENT_INTEL: u32 = 125;

pub struct Session {
    display: Rc<Display>,
    stream: Stream,
    bits_per_second: u32,
    spare_percent: u32,
    /// The card does not know this bitrate yet.
    new_bitrate: bool,
    converter: Part,
    encoder: Part,
    /// The image in the encoder's colours.
    input: VASurfaceID,
    /// What the player sees of the last picture, and of the one before. They take turns.
    seen: [VASurfaceID; 2],
    output: VABufferID,
    imports: Vec<(Arc<DmaBuf>, VASurfaceID)>,
    /// Pictures since the last key frame, or nothing before the first one.
    number: Option<u32>,
    data: Vec<u8>,
}

/// A part of the card that works for us.
struct Part {
    config: VAConfigID,
    context: VAContextID,
}

const NO_PART: Part = Part {
    config: NONE,
    context: NONE,
};

impl Session {
    pub fn new(display: Rc<Display>, config: EncoderConfig) -> Result<Self, Error> {
        let cannot = |why: &str| Error::CannotEncode(format!("{why} ({})", display.driver()));
        let ways = [VAEntrypointEncSlice, VAEntrypointEncSliceLP];
        let way = display.first_of(PROFILE, &ways);
        let way = (
            PROFILE,
            way.ok_or_else(|| cannot("it has no encoder for HEVC"))?,
        );
        let ability = |kind| display.ability(way, kind);

        let (width, height) = (config.mode.width(), config.mode.height());
        let most = (
            ability(VAConfigAttribMaxPictureWidth)?.unwrap_or(u32::MAX),
            ability(VAConfigAttribMaxPictureHeight)?.unwrap_or(u32::MAX),
        );
        if width > most.0 || height > most.1 {
            let (w, h) = most;
            return Err(cannot(&format!("{width}x{height} is more than {w}x{h}")));
        }
        if ability(VAConfigAttribRateControl)?.unwrap_or(0) & VA_RC_CBR == 0 {
            return Err(cannot("it cannot keep to a bitrate"));
        }
        let packed = VA_ENC_PACKED_HEADER_SEQUENCE | VA_ENC_PACKED_HEADER_SLICE;
        if ability(VAConfigAttribEncPackedHeaders)?.unwrap_or(0) & packed != packed {
            return Err(cannot("it does not take our headers"));
        }
        let blocks = ability(VAConfigAttribEncHEVCBlockSizes)?;
        let features = ability(VAConfigAttribEncHEVCFeatures)?;
        let tools = blocks.zip(features).and_then(|(b, f)| tools(b, f));
        let tools = tools.ok_or_else(|| cannot("its driver is too old"))?;

        // From here on, `Drop` cleans up after an error.
        let mut this = Self {
            display: Rc::clone(&display),
            stream: Stream {
                width,
                height,
                coded_width: width,
                coded_height: height,
                refresh_hz: config.mode.refresh_hz(),
                level: Level::of(width, height, config.mode.refresh_hz(), 0),
                tools,
            },
            bits_per_second: config.bits_per_second,
            spare_percent: match display.driver().contains("Intel") {
                true => SPARE_PERCENT_INTEL,
                false => SPARE_PERCENT,
            },
            new_bitrate: true,
            converter: NO_PART,
            encoder: NO_PART,
            input: NONE,
            seen: [NONE; 2],
            output: NONE,
            imports: Vec::new(),
            number: None,
            data: Vec::new(),
        };
        this.encoder.config = display.create_config(
            way,
            &[
                (VAConfigAttribRTFormat, VA_RT_FORMAT_YUV420),
                (VAConfigAttribRateControl, VA_RC_CBR),
                (VAConfigAttribEncPackedHeaders, packed),
            ],
        )?;
        let (across, down) = display.alignment(this.encoder.config)?;
        let block = 1 << tools.min_block;
        let stream = &mut this.stream;
        stream.coded_width = width.next_multiple_of(block.max(across));
        stream.coded_height = height.next_multiple_of(block.max(down));
        let coded = (stream.coded_width, stream.coded_height);
        let hz = stream.refresh_hz;
        stream.level = Level::of(coded.0, coded.1, hz, config.bits_per_second);

        this.encoder.context = display.create_context(this.encoder.config, coded)?;
        // No picture is ever larger than the image itself, with some room for the headers.
        let size = coded.0 * coded.1 * 3 / 2 + 65_536;
        this.output = display.create_output(this.encoder.context, size)?;

        let none = VAProfileNone;
        let converter = display.first_of(none, &[VAEntrypointVideoProc]);
        let converter = converter.ok_or_else(|| cannot("it does not convert colours"))?;
        this.converter.config = display.create_config((none, converter), &[])?;
        this.converter.context = display.create_context(this.converter.config, coded)?;

        let mut images = [NONE; 3];
        let made = display.create_images(coded, &mut images);
        [this.input, this.seen[0], this.seen[1]] = images;
        made?;
        Ok(this)
    }

    pub fn set_bitrate(&mut self, bits_per_second: u32) {
        self.new_bitrate |= self.bits_per_second != bits_per_second;
        self.bits_per_second = bits_per_second;
    }

    /// Brings an image into the encoder's memory and colours, on the GPU.
    pub fn copy_from(&mut self, image: &Arc<DmaBuf>) -> Result<(), Error> {
        let Stream { width, height, .. } = self.stream;
        if (image.width, image.height) != (width, height) {
            let (w, h) = (image.width, image.height);
            return Err(Error::WrongImage(format!("its size is {w}x{h}")));
        }
        if image.fourcc != XRGB8888 {
            return Err(Error::WrongImage(format!("format {:#x}", image.fourcc)));
        }
        let from = self.import(image)?;
        let all = VARectangle {
            x: 0,
            y: 0,
            width: width as u16,
            height: height as u16,
        };
        let range = |range: u32| VAProcColorProperties {
            color_range: range as u8,
            ..Default::default()
        };
        let job = VAProcPipelineParameterBuffer {
            surface: from,
            // Without them, the edge of the coded picture would stretch the image.
            surface_region: &all,
            output_region: &all,
            // The same on both sides: otherwise the brightness would change too. What the
            // stream says about its colours has to fit.
            surface_color_standard: VAProcColorStandardBT709,
            output_color_standard: VAProcColorStandardBT709,
            input_color_properties: range(VA_SOURCE_RANGE_FULL),
            output_color_properties: range(VA_SOURCE_RANGE_REDUCED),
            output_background_color: 0xff00_0000,
            ..Default::default()
        };
        // SAFETY: the two regions live until this returns, and there are no other pointers.
        unsafe {
            self.display
                .convert(self.converter.context, self.input, &job)
        }
    }

    fn import(&mut self, image: &Arc<DmaBuf>) -> Result<VASurfaceID, Error> {
        if let Some((_, id)) = self.imports.iter().find(|i| Arc::ptr_eq(&i.0, image)) {
            return Ok(*id);
        }
        if self.imports.len() >= MAX_IMPORTS {
            self.forget_imports();
        }
        let size = image.fd.try_clone().map(File::from);
        let size = size.and_then(|mut file| file.seek(SeekFrom::End(0)));
        let size = size.map_err(|e| Error::WrongImage(e.to_string()))?;
        let mut about = VADRMPRIMESurfaceDescriptor {
            fourcc: VA_FOURCC_BGRX,
            width: image.width,
            height: image.height,
            num_objects: 1,
            num_layers: 1,
            ..Default::default()
        };
        about.objects[0].fd = image.fd.as_raw_fd();
        about.objects[0].size = size as u32;
        about.objects[0].drm_format_modifier = image.modifier;
        about.layers[0].drm_format = image.fourcc;
        about.layers[0].num_planes = 1;
        about.layers[0].offset[0] = image.offset;
        about.layers[0].pitch[0] = image.stride;
        let id = self.display.import(&about)?;
        self.imports.push((Arc::clone(image), id));
        Ok(id)
    }

    fn forget_imports(&mut self) {
        for (_, id) in self.imports.drain(..) {
            self.display.destroy_image(id);
        }
    }

    /// Encodes the image that was copied last. Returns the data, and whether it is a key
    /// frame.
    pub fn encode(&mut self, force_key: bool) -> Result<(&[u8], bool), Error> {
        let number = match self.number {
            Some(last) if !force_key => last.wrapping_add(1),
            _ => 0,
        };
        // After half a year at 120 Hz without a key frame, the numbers start again with one.
        let number = if number > i32::MAX as u32 { 0 } else { number };
        let key = number == 0;
        let [now, before] = self.seen;

        let mut orders = Orders::new(&self.display, self.encoder.context);
        if key {
            orders.add(VAEncSequenceParameterBufferType, &[self.sequence()])?;
        }
        if key || self.new_bitrate {
            self.order_bitrate(&mut orders)?;
        }
        let picture = self.picture(number, now, before);
        orders.add(VAEncPictureParameterBufferType, &[picture])?;
        if key {
            order_header(&mut orders, VAEncPackedHeaderSequence, &self.stream.start())?;
        }
        order_header(
            &mut orders,
            VAEncPackedHeaderSlice,
            &self.stream.slice(number),
        )?;
        orders.add(VAEncSliceParameterBufferType, &[self.slice(&picture)])?;
        orders.run(self.input)?;

        self.data.clear();
        self.display.wait(self.input)?;
        self.display.read(self.output, &mut self.data)?;
        self.new_bitrate = false;
        self.number = Some(number);
        self.seen = [before, now];
        Ok((&self.data, key))
    }

    fn order_bitrate(&self, orders: &mut Orders<'_>) -> Result<(), Error> {
        let (bits, hz) = (self.bits_per_second, self.stream.refresh_hz);
        let spare = (bits / hz / 100 * self.spare_percent).max(1);
        let mut rate = VAEncMiscParameterRateControl {
            bits_per_second: bits,
            target_percentage: 100,
            window_size: (u64::from(spare) * 1000 / u64::from(bits.max(1))).max(1) as u32,
            initial_qp: u32::from(START_QP),
            ..Default::default()
        };
        let mut flags = _VAEncMiscParameterRateControl__bindgen_ty_1__bindgen_ty_1::default();
        // A still picture needs less, and nobody gains from sending zeros.
        flags.set_disable_bit_stuffing(1);
        // Every image has to come out as a picture.
        flags.set_disable_frame_skip(1);
        rate.rc_flags.bits = flags;
        let kind = VAEncMiscParameterBufferType;
        let rate = Misc {
            kind: VAEncMiscParameterTypeRateControl,
            data: rate,
        };
        orders.add(kind, &[rate])?;
        // After the bitrate, which sets these to values of its own in AMD's driver.
        let buffer = Misc {
            kind: VAEncMiscParameterTypeHRD,
            data: VAEncMiscParameterHRD {
                initial_buffer_fullness: spare / 4 * 3,
                buffer_size: spare,
                ..Default::default()
            },
        };
        orders.add(kind, &[buffer])?;
        let pictures = Misc {
            kind: VAEncMiscParameterTypeFrameRate,
            data: VAEncMiscParameterFrameRate {
                framerate: 1 << 16 | hz,
                ..Default::default()
            },
        };
        orders.add(kind, &[pictures])
    }

    // What follows says the same as the headers that we write. The driver wants both.

    fn sequence(&self) -> VAEncSequenceParameterBufferHEVC {
        let Stream { tools, level, .. } = self.stream;
        let mut flags = _VAEncSequenceParameterBufferHEVC__bindgen_ty_1__bindgen_ty_1::default();
        flags.set_chroma_format_idc(1);
        flags.set_amp_enabled_flag(tools.asymmetric.into());
        flags.set_sample_adaptive_offset_enabled_flag(tools.sample_offset.into());
        flags.set_sps_temporal_mvp_enabled_flag(tools.temporal_vectors.into());
        VAEncSequenceParameterBufferHEVC {
            general_profile_idc: 1,
            general_level_idc: level.idc,
            general_tier_flag: level.high_tier.into(),
            // As long as it goes: key frames come only when asked for.
            intra_period: i32::MAX as u32,
            intra_idr_period: i32::MAX as u32,
            ip_period: 1,
            bits_per_second: self.bits_per_second,
            pic_width_in_luma_samples: self.stream.coded_width as u16,
            pic_height_in_luma_samples: self.stream.coded_height as u16,
            seq_fields: _VAEncSequenceParameterBufferHEVC__bindgen_ty_1 { bits: flags },
            log2_min_luma_coding_block_size_minus3: tools.min_block - 3,
            log2_diff_max_min_luma_coding_block_size: tools.max_block - tools.min_block,
            log2_min_transform_block_size_minus2: tools.min_transform - 2,
            log2_diff_max_min_transform_block_size: tools.max_transform - tools.min_transform,
            max_transform_hierarchy_depth_inter: tools.depth_inter,
            max_transform_hierarchy_depth_intra: tools.depth_intra,
            ..Default::default()
        }
    }

    fn picture(
        &self,
        number: u32,
        now: VASurfaceID,
        before: VASurfaceID,
    ) -> VAEncPictureParameterBufferHEVC {
        let (tools, key) = (self.stream.tools, number == 0);
        let mut flags = _VAEncPictureParameterBufferHEVC__bindgen_ty_1__bindgen_ty_1::default();
        flags.set_idr_pic_flag(key.into());
        flags.set_coding_type(if key { 1 } else { 2 });
        flags.set_reference_pic_flag(1);
        flags.set_transform_skip_enabled_flag(tools.transform_skip.into());
        flags.set_cu_qp_delta_enabled_flag(tools.qp_delta.into());
        let mut references = [NO_PICTURE; 15];
        if !key {
            references[0] = VAPictureHEVC {
                picture_id: before,
                pic_order_cnt: number as i32 - 1,
                flags: VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE,
                ..Default::default()
            };
        }
        VAEncPictureParameterBufferHEVC {
            decoded_curr_pic: VAPictureHEVC {
                picture_id: now,
                pic_order_cnt: number as i32,
                ..Default::default()
            },
            reference_frames: references,
            coded_buf: self.output,
            collocated_ref_pic_index: if tools.temporal_vectors { 0 } else { 0xff },
            pic_init_qp: START_QP,
            diff_cu_qp_delta_depth: self.stream.qp_delta_depth(),
            nal_unit_type: if key { KEY } else { FOLLOWING },
            pic_fields: _VAEncPictureParameterBufferHEVC__bindgen_ty_1 { bits: flags },
            ..Default::default()
        }
    }

    fn slice(&self, picture: &VAEncPictureParameterBufferHEVC) -> VAEncSliceParameterBufferHEVC {
        let Stream {
            tools,
            coded_width,
            coded_height,
            ..
        } = self.stream;
        let key = picture.nal_unit_type == KEY;
        let block = 1 << tools.max_block;
        let mut flags = _VAEncSliceParameterBufferHEVC__bindgen_ty_1__bindgen_ty_1::default();
        flags.set_last_slice_of_pic_flag(1);
        flags.set_slice_temporal_mvp_enabled_flag((tools.temporal_vectors && !key).into());
        flags.set_slice_sao_luma_flag(tools.sample_offset.into());
        flags.set_slice_sao_chroma_flag(tools.sample_offset.into());
        flags.set_collocated_from_l0_flag(1);
        let mut references = [NO_PICTURE; 15];
        references[0] = picture.reference_frames[0];
        VAEncSliceParameterBufferHEVC {
            num_ctu_in_slice: coded_width.div_ceil(block) * coded_height.div_ceil(block),
            slice_type: if key { 2 } else { 1 },
            ref_pic_list0: references,
            ref_pic_list1: [NO_PICTURE; 15],
            max_num_merge_cand: 5,
            slice_fields: _VAEncSliceParameterBufferHEVC__bindgen_ty_1 { bits: flags },
            ..Default::default()
        }
    }
}

const NO_PICTURE: VAPictureHEVC = VAPictureHEVC {
    picture_id: NONE,
    pic_order_cnt: 0,
    flags: VA_PICTURE_HEVC_INVALID,
    va_reserved: [0; 4],
};

fn order_header(
    orders: &mut Orders<'_>,
    kind: VAEncPackedHeaderType,
    data: &[u8],
) -> Result<(), Error> {
    let about = VAEncPackedHeaderParameterBuffer {
        type_: kind,
        bit_length: data.len() as u32 * 8,
        has_emulation_bytes: 1,
        ..Default::default()
    };
    orders.add(VAEncPackedHeaderParameterBufferType, &[about])?;
    orders.add(VAEncPackedHeaderDataBufferType, data)
}

/// Translates what the card says about itself. Nothing if that makes no sense.
fn tools(blocks: u32, features: u32) -> Option<Tools> {
    let blocks = VAConfigAttribValEncHEVCBlockSizes { value: blocks };
    let features = VAConfigAttribValEncHEVCFeatures { value: features };
    // SAFETY: both members of these unions are the same 32 bits.
    let (blocks, features) = unsafe { (blocks.bits, features.bits) };
    let tools = Tools {
        min_block: blocks.log2_min_luma_coding_block_size_minus3() as u8 + 3,
        max_block: blocks.log2_max_coding_tree_block_size_minus3() as u8 + 3,
        min_transform: blocks.log2_min_luma_transform_block_size_minus2() as u8 + 2,
        max_transform: blocks.log2_max_luma_transform_block_size_minus2() as u8 + 2,
        depth_inter: blocks.max_max_transform_hierarchy_depth_inter() as u8,
        depth_intra: blocks.max_max_transform_hierarchy_depth_intra() as u8,
        asymmetric: features.amp() != 0,
        sample_offset: features.sao() != 0,
        temporal_vectors: features.temporal_mvp() != 0,
        transform_skip: features.transform_skip() != 0,
        qp_delta: features.cu_qp_delta() != 0,
    };
    let good = (4..=6).contains(&tools.max_block)
        && tools.min_block <= tools.max_block
        && tools.min_transform < tools.min_block
        && tools.min_transform <= tools.max_transform
        && tools.max_transform <= tools.max_block.min(5);
    good.then_some(tools)
}

impl Drop for Session {
    fn drop(&mut self) {
        self.forget_imports();
        let display = &self.display;
        display.destroy_buffer(self.output);
        for part in [&self.converter, &self.encoder] {
            display.destroy_context(part.context);
            display.destroy_config(part.config);
        }
        for image in [self.input, self.seen[0], self.seen[1]] {
            display.destroy_image(image);
        }
    }
}

#[test]
fn a_card_that_makes_no_sense_is_refused() {
    let sizes = |block: (u32, u32), transform: (u32, u32)| {
        let mut bits = VAConfigAttribValEncHEVCBlockSizes__bindgen_ty_1::default();
        bits.set_log2_min_luma_coding_block_size_minus3(block.0);
        bits.set_log2_max_coding_tree_block_size_minus3(block.1);
        bits.set_log2_min_luma_transform_block_size_minus2(transform.0);
        bits.set_log2_max_luma_transform_block_size_minus2(transform.1);
        // SAFETY: both members of this union are the same 32 bits.
        tools(
            unsafe { VAConfigAttribValEncHEVCBlockSizes { bits }.value },
            0,
        )
    };
    // The Radeon 680M: blocks from 8 to 64 pixels, transforms from 4 to 32.
    let good = sizes((0, 3), (0, 3)).unwrap();
    assert_eq!((good.min_block, good.max_block), (3, 6));
    assert_eq!((good.min_transform, good.max_transform), (2, 5));
    assert_eq!(tools(0, 0), None);
    assert_eq!(sizes((3, 2), (0, 3)), None);
    assert_eq!(sizes((0, 3), (3, 3)), None);
    assert_eq!(sizes((1, 3), (1, 0)), None);
}
