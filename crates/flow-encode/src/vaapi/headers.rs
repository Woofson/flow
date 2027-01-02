//! The headers of a HEVC stream, which we write ourselves with VA-API.
//!
//! The names are those of the standard, ITU-T H.265, with its section in brackets. The
//! stream has one layer and one slice per picture, and a picture refers only to the one
//! before it.

/// What the encoder of the card can do, as it told us.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tools {
    /// Sizes as powers of two: 6 means 64 pixels.
    pub min_block: u8,
    pub max_block: u8,
    pub min_transform: u8,
    pub max_transform: u8,
    pub depth_inter: u8,
    pub depth_intra: u8,
    pub asymmetric: bool,
    pub sample_offset: bool,
    pub temporal_vectors: bool,
    pub transform_skip: bool,
    pub qp_delta: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Stream {
    pub width: u32,
    pub height: u32,
    /// With the edge that the card needs. Players cut it off.
    pub coded_width: u32,
    pub coded_height: u32,
    pub refresh_hz: u32,
    pub level: Level,
    pub tools: Tools,
}

/// How much a player has to manage (A.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level {
    /// `general_level_idc`, 30 times the number of the level.
    pub idc: u8,
    pub high_tier: bool,
}

/// `pic_init_qp` and the quality of the first picture, before the bitrate decides.
pub const START_QP: u8 = 30;
/// How many bits of the number of a picture are sent.
const NUMBER_BITS: u32 = 8;

const VPS: u8 = 32;
const SPS: u8 = 33;
const PPS: u8 = 34;
/// `IDR_W_RADL`: can be decoded without any earlier picture.
pub const KEY: u8 = 19;
/// `TRAIL_R`: an ordinary picture that later ones refer to.
pub const FOLLOWING: u8 = 1;

impl Level {
    /// The lowest one that allows this stream, from tables A.8 and A.9.
    pub fn of(width: u32, height: u32, refresh_hz: u32, bits_per_second: u32) -> Self {
        // Level, pixels per picture, pixels per second, kbit/s in the main and high tier.
        const LEVELS: [(u8, u32, u64, u32, u32); 9] = [
            (93, 983_040, 33_177_600, 10_000, 10_000),
            (120, 2_228_224, 66_846_720, 12_000, 30_000),
            (123, 2_228_224, 133_693_440, 20_000, 50_000),
            (150, 8_912_896, 267_386_880, 25_000, 100_000),
            (153, 8_912_896, 534_773_760, 40_000, 160_000),
            (156, 8_912_896, 1_069_547_520, 60_000, 240_000),
            (180, 35_651_584, 1_069_547_520, 60_000, 240_000),
            (183, 35_651_584, 2_139_095_040, 120_000, 480_000),
            (186, 35_651_584, 4_278_190_080, 240_000, 800_000),
        ];
        let size = width * height;
        let rate = u64::from(size) * u64::from(refresh_hz);
        let kbits = bits_per_second.div_ceil(1000);
        let fits = |l: &&(u8, u32, u64, u32, u32)| {
            // The sides are limited too, to the square root of 8 times the size.
            let side = u64::from(width.max(height));
            size <= l.1 && side * side <= 8 * u64::from(l.1) && rate <= l.2 && kbits <= l.4
        };
        let level = LEVELS.iter().find(fits).unwrap_or(&LEVELS[8]);
        Self {
            idc: level.0,
            high_tier: kbits > level.3,
        }
    }
}

impl Stream {
    /// What a player needs before the first picture: VPS, SPS and PPS.
    pub fn start(&self) -> Vec<u8> {
        let mut all = self.video();
        all.extend(self.sequence());
        all.extend(self.picture());
        all
    }

    /// 7.3.2.1
    fn video(&self) -> Vec<u8> {
        let mut w = Writer::new(VPS);
        w.bits(0, 4); // vps_video_parameter_set_id
        w.bits(0b11, 2); // vps_base_layer_internal_flag, vps_base_layer_available_flag
        w.bits(0, 6); // vps_max_layers_minus1
        w.bits(0, 3); // vps_max_sub_layers_minus1
        w.flag(true); // vps_temporal_id_nesting_flag
        w.bits(0xffff, 16); // vps_reserved_0xffff_16bits
        self.profile(&mut w);
        buffering(&mut w);
        w.bits(0, 6); // vps_max_layer_id
        w.number(0); // vps_num_layer_sets_minus1
        self.timing(&mut w);
        w.number(0); // vps_num_hrd_parameters
        w.flag(false); // vps_extension_flag
        w.finish()
    }

    /// 7.3.2.2
    fn sequence(&self) -> Vec<u8> {
        let tools = &self.tools;
        let mut w = Writer::new(SPS);
        w.bits(0, 4); // sps_video_parameter_set_id
        w.bits(0, 3); // sps_max_sub_layers_minus1
        w.flag(true); // sps_temporal_id_nesting_flag
        self.profile(&mut w);
        w.number(0); // sps_seq_parameter_set_id
        w.number(1); // chroma_format_idc: 4:2:0
        w.number(self.coded_width);
        w.number(self.coded_height);
        let edge = (
            self.coded_width - self.width,
            self.coded_height - self.height,
        );
        w.flag(edge != (0, 0)); // conformance_window_flag
        if edge != (0, 0) {
            // Left, right, top, bottom, in steps of two pixels.
            for offset in [0, edge.0 / 2, 0, edge.1 / 2] {
                w.number(offset);
            }
        }
        w.number(0); // bit_depth_luma_minus8
        w.number(0); // bit_depth_chroma_minus8
        w.number(NUMBER_BITS - 4); // log2_max_pic_order_cnt_lsb_minus4
        buffering(&mut w);
        w.number(u32::from(tools.min_block - 3));
        w.number(u32::from(tools.max_block - tools.min_block));
        w.number(u32::from(tools.min_transform - 2));
        w.number(u32::from(tools.max_transform - tools.min_transform));
        w.number(u32::from(tools.depth_inter));
        w.number(u32::from(tools.depth_intra));
        w.flag(false); // scaling_list_enabled_flag
        w.flag(tools.asymmetric); // amp_enabled_flag
        w.flag(tools.sample_offset); // sample_adaptive_offset_enabled_flag
        w.flag(false); // pcm_enabled_flag
        w.number(0); // num_short_term_ref_pic_sets: each picture says it itself
        w.flag(false); // long_term_ref_pics_present_flag
        w.flag(tools.temporal_vectors); // sps_temporal_mvp_enabled_flag
        w.flag(false); // strong_intra_smoothing_enabled_flag
        w.flag(true); // vui_parameters_present_flag
        self.usability(&mut w);
        w.flag(false); // sps_extension_present_flag
        w.finish()
    }

    /// The VUI (E.2.1). Without the colours in it, players would have to guess.
    fn usability(&self, w: &mut Writer) {
        w.flag(false); // aspect_ratio_info_present_flag
        w.flag(false); // overscan_info_present_flag
        w.flag(true); // video_signal_type_present_flag
        w.bits(5, 3); // video_format: unspecified
        w.flag(false); // video_full_range_flag
        w.flag(true); // colour_description_present_flag
        w.bits(1, 8); // colour_primaries: BT.709
        w.bits(13, 8); // transfer_characteristics: sRGB
        w.bits(1, 8); // matrix_coeffs: BT.709
        w.flag(false); // chroma_loc_info_present_flag
        w.flag(false); // neutral_chroma_indication_flag
        w.flag(false); // field_seq_flag
        w.flag(false); // frame_field_info_present_flag
        w.flag(false); // default_display_window_flag
        self.timing(w);
        w.flag(false); // vui_hrd_parameters_present_flag
        w.flag(false); // bitstream_restriction_flag
    }

    /// The same fields in the VPS and the VUI, except for what follows them.
    fn timing(&self, w: &mut Writer) {
        w.flag(true); // timing_info_present_flag
        w.bits(1, 32); // num_units_in_tick
        w.bits(self.refresh_hz, 32); // time_scale
        w.flag(false); // poc_proportional_to_timing_flag
    }

    /// 7.3.2.3
    fn picture(&self) -> Vec<u8> {
        let tools = &self.tools;
        let mut w = Writer::new(PPS);
        w.number(0); // pps_pic_parameter_set_id
        w.number(0); // pps_seq_parameter_set_id
        w.flag(false); // dependent_slice_segments_enabled_flag
        w.flag(false); // output_flag_present_flag
        w.bits(0, 3); // num_extra_slice_header_bits
        w.flag(false); // sign_data_hiding_enabled_flag
        w.flag(false); // cabac_init_present_flag
        w.number(0); // num_ref_idx_l0_default_active_minus1
        w.number(0); // num_ref_idx_l1_default_active_minus1
        w.signed(i32::from(START_QP) - 26); // init_qp_minus26
        w.flag(false); // constrained_intra_pred_flag
        w.flag(tools.transform_skip); // transform_skip_enabled_flag
        w.flag(tools.qp_delta); // cu_qp_delta_enabled_flag
        if tools.qp_delta {
            w.number(u32::from(self.qp_delta_depth()));
        }
        w.signed(0); // pps_cb_qp_offset
        w.signed(0); // pps_cr_qp_offset
        w.flag(false); // pps_slice_chroma_qp_offsets_present_flag
        w.flag(false); // weighted_pred_flag
        w.flag(false); // weighted_bipred_flag
        w.flag(false); // transquant_bypass_enabled_flag
        w.flag(false); // tiles_enabled_flag
        w.flag(false); // entropy_coding_sync_enabled_flag
        w.flag(false); // pps_loop_filter_across_slices_enabled_flag
        w.flag(false); // deblocking_filter_control_present_flag
        w.flag(false); // pps_scaling_list_data_present_flag
        w.flag(false); // lists_modification_present_flag
        w.number(0); // log2_parallel_merge_level_minus2
        w.flag(false); // slice_segment_header_extension_present_flag
        w.flag(false); // pps_extension_present_flag
        w.finish()
    }

    /// `diff_cu_qp_delta_depth`: the quality may change in every block.
    pub fn qp_delta_depth(&self) -> u8 {
        match self.tools.qp_delta {
            true => self.tools.max_block - self.tools.min_block,
            false => 0,
        }
    }

    /// The start of a picture, which is number `number` since the last key frame, and that
    /// one itself if it is 0 (7.3.6).
    pub fn slice(&self, number: u32) -> Vec<u8> {
        let (key, tools) = (number == 0, &self.tools);
        let mut w = Writer::new(if key { KEY } else { FOLLOWING });
        w.flag(true); // first_slice_segment_in_pic_flag
        if key {
            w.flag(false); // no_output_of_prior_pics_flag
        }
        w.number(0); // slice_pic_parameter_set_id
        w.number(if key { 2 } else { 1 }); // slice_type: I or P
        if !key {
            w.bits(number & ((1 << NUMBER_BITS) - 1), NUMBER_BITS); // slice_pic_order_cnt_lsb
            w.flag(false); // short_term_ref_pic_set_sps_flag
            w.number(1); // num_negative_pics: the picture before this one
            w.number(0); // num_positive_pics
            w.number(0); // delta_poc_s0_minus1
            w.flag(true); // used_by_curr_pic_s0_flag
            if tools.temporal_vectors {
                w.flag(true); // slice_temporal_mvp_enabled_flag
            }
        }
        if tools.sample_offset {
            w.bits(0b11, 2); // slice_sao_luma_flag, slice_sao_chroma_flag
        }
        if !key {
            w.flag(false); // num_ref_idx_active_override_flag
            w.number(0); // five_minus_max_num_merge_cand
        }
        w.signed(0); // slice_qp_delta
        // The same bits as at the end of the others: byte_alignment().
        w.finish()
    }

    /// 7.3.3
    fn profile(&self, w: &mut Writer) {
        w.bits(0, 2); // general_profile_space
        w.flag(self.level.high_tier); // general_tier_flag
        w.bits(1, 5); // general_profile_idc: Main
        w.bits(0x6000_0000, 32); // also playable as Main 10
        w.flag(true); // general_progressive_source_flag
        w.flag(false); // general_interlaced_source_flag
        w.flag(true); // general_non_packed_constraint_flag
        w.flag(true); // general_frame_only_constraint_flag
        w.bits(0, 32); // 44 reserved bits
        w.bits(0, 12);
        w.bits(u32::from(self.level.idc), 8);
    }
}

/// Players keep one earlier picture, and show each one at once.
fn buffering(w: &mut Writer) {
    w.flag(true); // sub_layer_ordering_info_present_flag
    w.number(1); // max_dec_pic_buffering_minus1
    w.number(0); // max_num_reorder_pics
    w.number(0); // max_latency_increase_plus1
}

/// Writes one NAL unit, bit by bit.
struct Writer {
    bytes: Vec<u8>,
    /// Bits that are free in the last byte.
    free: u32,
}

impl Writer {
    fn new(unit_type: u8) -> Self {
        Self {
            // nuh_temporal_id_plus1 is 1.
            bytes: vec![unit_type << 1, 1],
            free: 0,
        }
    }

    /// The lowest `count` bits, at most 32, the highest of them first.
    fn bits(&mut self, value: u32, count: u32) {
        for bit in (0..count).rev() {
            if self.free == 0 {
                self.bytes.push(0);
                self.free = 8;
            }
            self.free -= 1;
            if let Some(last) = self.bytes.last_mut() {
                *last |= ((value >> bit & 1) as u8) << self.free;
            }
        }
    }

    fn flag(&mut self, value: bool) {
        self.bits(u32::from(value), 1);
    }

    /// `ue(v)`: small numbers take fewer bits (9.2).
    fn number(&mut self, value: u32) {
        let value = value + 1;
        let length = value.ilog2();
        self.bits(0, length);
        self.bits(value, length + 1);
    }

    /// `se(v)`
    fn signed(&mut self, value: i32) {
        let twice = value.unsigned_abs() * 2;
        self.number(if value > 0 { twice - 1 } else { twice });
    }

    /// Fills the last byte, and returns the unit as it is in a stream: with its start code,
    /// and with an extra byte wherever the content looks like one (7.4.2).
    fn finish(mut self) -> Vec<u8> {
        self.flag(true);
        let mut unit = vec![0, 0, 0, 1];
        let mut zeros = 0;
        for byte in self.bytes {
            if zeros == 2 && byte <= 3 {
                unit.push(3);
                zeros = 0;
            }
            unit.push(byte);
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
        unit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads back what [`Writer`] wrote.
    struct Reader(Vec<bool>, usize);

    impl Reader {
        fn new(unit: &[u8]) -> Self {
            assert_eq!(unit[..4], [0, 0, 0, 1]);
            let mut bytes = Vec::new();
            for &byte in &unit[4..] {
                if !(byte == 3 && bytes.ends_with(&[0, 0])) {
                    bytes.push(byte);
                }
            }
            let bits = bytes
                .iter()
                .flat_map(|b| (0..8).rev().map(move |i| b >> i & 1 == 1));
            Self(bits.collect(), 0)
        }

        fn bits(&mut self, count: usize) -> u32 {
            let bits = &self.0[self.1..self.1 + count];
            self.1 += count;
            bits.iter().fold(0, |all, bit| all << 1 | u32::from(*bit))
        }

        fn number(&mut self) -> u32 {
            let mut length = 0;
            while self.bits(1) == 0 {
                length += 1;
            }
            (1 << length | self.bits(length)) - 1
        }
    }

    fn stream() -> Stream {
        Stream {
            width: 1920,
            height: 1080,
            coded_width: 1920,
            coded_height: 1088,
            refresh_hz: 60,
            level: Level::of(1920, 1088, 60, 30_000_000),
            tools: Tools {
                min_block: 3,
                max_block: 6,
                min_transform: 2,
                max_transform: 5,
                depth_inter: 3,
                depth_intra: 3,
                asymmetric: true,
                qp_delta: true,
                ..Default::default()
            },
        }
    }

    #[test]
    fn numbers_come_back() {
        let mut w = Writer::new(0);
        for n in [0, 1, 2, 7, 255, 5119] {
            w.number(n);
        }
        w.signed(-3);
        w.signed(3);
        let mut r = Reader::new(&w.finish());
        r.bits(16);
        for n in [0, 1, 2, 7, 255, 5119, 6, 5] {
            assert_eq!(r.number(), n);
        }
    }

    #[test]
    fn nothing_in_a_unit_looks_like_a_start() {
        for refresh in [1, 2, 3, 60, 256, 0x0100_0000] {
            let stream = Stream {
                refresh_hz: refresh,
                ..stream()
            };
            for unit in [stream.video(), stream.sequence(), stream.picture()] {
                let inside = &unit[4..];
                assert!(!inside.windows(3).any(|w| w[..2] == [0, 0] && w[2] < 3));
            }
        }
    }

    #[test]
    fn the_size_is_that_of_the_screen() {
        let mut r = Reader::new(&stream().sequence());
        // The unit's own header, the first 8 bits and the profile.
        r.bits(16 + 8);
        r.bits(32);
        r.bits(32);
        r.bits(32);
        assert_eq!((r.number(), r.number()), (0, 1));
        assert_eq!((r.number(), r.number()), (1920, 1088));
        assert_eq!(r.bits(1), 1);
        assert_eq!([0; 4].map(|_| r.number()), [0, 0, 0, 4]);
    }

    #[test]
    fn pictures_count_on_and_start_again() {
        let stream = stream();
        let kind = |unit: &[u8]| unit[4] >> 1;
        assert_eq!(kind(&stream.slice(0)), KEY);
        for number in [1, 255, 256, 1000] {
            let unit = stream.slice(number);
            assert_eq!(kind(&unit), FOLLOWING);
            let mut r = Reader::new(&unit);
            r.bits(16 + 1);
            assert_eq!((r.number(), r.number()), (0, 1));
            assert_eq!(r.bits(8), number % 256);
        }
    }

    #[test]
    fn levels() {
        let level = |w, h, hz, mbit: u32| {
            let l = Level::of(w, h, hz, mbit * 1_000_000);
            (l.idc, l.high_tier)
        };
        assert_eq!(level(1280, 720, 30, 5), (93, false));
        assert_eq!(level(1920, 1088, 60, 20), (123, false));
        assert_eq!(level(1920, 1088, 60, 30), (123, true));
        assert_eq!(level(1920, 1088, 120, 30), (150, true));
        assert_eq!(level(2560, 1600, 60, 30), (150, true));
        assert_eq!(level(5120, 1440, 120, 60), (156, false));
        // More than any level allows still gets the highest one.
        assert_eq!(level(8192, 8192, 240, 60).0, 186);
    }
}
