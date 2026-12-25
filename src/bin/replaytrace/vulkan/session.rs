// SPDX-License-Identifier: MIT

//! The video session: the encoder's state on the GPU, and the parameter sets of its stream.
//!
//! Clause and table numbers refer to Rec. ITU-T H.264.

use core::ptr;

use ash::vk::{
    self,
    native::{
        __BindgenBitfieldUnit,
        StdVideoH264AspectRatioIdc_STD_VIDEO_H264_ASPECT_RATIO_IDC_UNSPECIFIED,
        StdVideoH264ChromaFormatIdc_STD_VIDEO_H264_CHROMA_FORMAT_IDC_420,
        StdVideoH264LevelIdc,
        StdVideoH264LevelIdc_STD_VIDEO_H264_LEVEL_IDC_5_1,
        StdVideoH264PictureParameterSet,
        StdVideoH264PocType_STD_VIDEO_H264_POC_TYPE_2,
        StdVideoH264PpsFlags,
        StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_HIGH,
        StdVideoH264SequenceParameterSet,
        StdVideoH264SequenceParameterSetVui,
        StdVideoH264SpsFlags,
        StdVideoH264SpsVuiFlags,
        StdVideoH264WeightedBipredIdc_STD_VIDEO_H264_WEIGHTED_BIPRED_IDC_DEFAULT, //
    },
};

use super::{
    Error,
    device::Gpu,
    profile::{
        ACTIVE_REFERENCES,
        Capabilities,
        DPB_SLOTS,
        SOURCE_FORMAT, //
    },
    valve, //
};
use crate::stream;

/// The level of the stream: the lowest whose limits (table A-1) hold 2560x1440 at 60 Hz, which
/// is 14 400 macroblocks a picture and 864 000 a second. Level 5 stops at 589 824 a second.
pub(super) const LEVEL: StdVideoH264LevelIdc = StdVideoH264LevelIdc_STD_VIDEO_H264_LEVEL_IDC_5_1;

/// Side of a macroblock in luma samples (clause 3.84).
pub(super) const MACROBLOCK: u32 = 16;
const _: () = assert!(
    stream::WIDTH.is_multiple_of(MACROBLOCK) && stream::HEIGHT.is_multiple_of(MACROBLOCK),
    "the sequence parameter set declares no cropping"
);

/// `log2_max_frame_num_minus4` (clause 7.4.2.1.1): `frame_num` counts in 8 bits.
const LOG2_MAX_FRAME_NUM_MINUS4: u8 = 4;
/// `MaxFrameNum` (clause 7.4.2.1.1), the number at which `frame_num` wraps.
const MAX_FRAME_NUM: u32 = 1 << (LOG2_MAX_FRAME_NUM_MINUS4 + 4);
const _: () = assert!(
    stream::IDR_PERIOD <= MAX_FRAME_NUM,
    "the encoder counts frame_num from each IDR picture and never wraps it"
);

/// Identifier of the one sequence parameter set and of the one picture parameter set.
pub(super) const PARAMETER_SET_ID: u8 = 0;

/// `video_format` 5 of table E-2: the source is not one of the analogue formats.
const VIDEO_FORMAT_UNSPECIFIED: u8 = 5;
/// Clock ticks one frame lasts (clause E.2.1): the clock of the timing information counts
/// fields, of which a frame has two.
const TICKS_PER_FRAME: u32 = 2;

/// The encoder preset: the driver's fastest. The recorder shares the GPU with a game, and at
/// 30 Mbit/s the slower presets buy little.
pub(super) const QUALITY_LEVEL: u32 = 0;

/// A video session with memory and parameter sets.
///
/// # Invariants
///
/// Each handle is null or a live object of the device the session was created on, and
/// `parameter_sets` holds what that device's driver wrote for `parameters`.
pub(super) struct Session {
    pub(super) session: vk::VideoSessionKHR,
    /// The memory bound to the session.
    memory: Vec<vk::DeviceMemory>,
    pub(super) parameters: vk::VideoSessionParametersKHR,
    /// The sequence and the picture parameter set as an annex B byte stream, as the driver
    /// encodes them. That can differ from what it was given, since a driver overrides what its
    /// hardware cannot do.
    pub(super) parameter_sets: Vec<u8>,
}

impl Session {
    /// A session that holds nothing, which [`Session::destroy`] accepts.
    pub(super) const fn null() -> Self {
        // INVARIANT: Every handle is null.
        Self {
            session: vk::VideoSessionKHR::null(),
            memory: Vec::new(),
            parameters: vk::VideoSessionParametersKHR::null(),
            parameter_sets: Vec::new(),
        }
    }

    /// Creates the session's objects. On failure, the ones already created stay in `self`.
    ///
    /// # Safety
    ///
    /// `self` must hold nothing, `profile` must head a valid chain, and `capabilities` and
    /// `reference_format` must be what `gpu` reported for it.
    pub(super) unsafe fn fill(
        &mut self,
        gpu: &Gpu,
        profile: &vk::VideoProfileInfoKHR<'_>,
        capabilities: &Capabilities,
        reference_format: vk::Format,
    ) -> Result<(), Error> {
        let mut h264 = vk::VideoEncodeH264SessionCreateInfoKHR::default()
            .use_max_level_idc(true)
            .max_level_idc(LEVEL);
        let mut rgb_conversion = valve::VideoEncodeSessionRgbConversionCreateInfoVALVE {
            rgb_model: valve::VideoEncodeRgbModelConversionFlagsVALVE::YCBCR_709,
            rgb_range: valve::VideoEncodeRgbRangeCompressionFlagsVALVE::NARROW_RANGE,
            x_chroma_offset: valve::VideoEncodeRgbChromaOffsetFlagsVALVE::COSITED_EVEN,
            y_chroma_offset: valve::VideoEncodeRgbChromaOffsetFlagsVALVE::MIDPOINT,
            ..Default::default()
        };
        let info = vk::VideoSessionCreateInfoKHR::default()
            .queue_family_index(gpu.encode_family)
            .video_profile(profile)
            .picture_format(SOURCE_FORMAT)
            .max_coded_extent(vk::Extent2D {
                width: stream::WIDTH,
                height: stream::HEIGHT,
            })
            .reference_picture_format(reference_format)
            .max_dpb_slots(DPB_SLOTS)
            .max_active_reference_pictures(ACTIVE_REFERENCES)
            .std_header_version(&capabilities.std_header_version)
            .push_next(&mut h264)
            .push_next(&mut rgb_conversion);
        let video = gpu.video.fp();
        let device = gpu.device.handle();

        // SAFETY: By the invariant of `Gpu` the device is live with the extensions of every
        // structure of `info`, and the caller guarantees that the driver supports what `info`
        // asks for. `self.session` is null, so nothing is overwritten.
        unsafe {
            (video.create_video_session_khr)(
                device,
                &raw const info,
                ptr::null(),
                &raw mut self.session,
            )
        }
        .result()
        .map_err(Error::vulkan("vkCreateVideoSessionKHR"))?;

        // SAFETY: The session was created above on the caller's live device.
        unsafe { self.bind_memory(gpu) }?;
        // SAFETY: As above, and the session has its memory.
        unsafe { self.create_parameters(gpu) }
    }

    /// Allocates the memory the session asks for and binds it.
    ///
    /// # Safety
    ///
    /// `self.session` must be a live session of `gpu` without memory.
    unsafe fn bind_memory(&mut self, gpu: &Gpu) -> Result<(), Error> {
        let video = gpu.video.fp();
        let device = gpu.device.handle();
        let failed = || Error::vulkan("vkGetVideoSessionMemoryRequirementsKHR");

        let mut count = 0;
        // SAFETY: The caller guarantees a live session. A null array asks for the count only.
        unsafe {
            (video.get_video_session_memory_requirements_khr)(
                device,
                self.session,
                &raw mut count,
                ptr::null_mut(),
            )
        }
        .result()
        .map_err(failed())?;
        let mut requirements =
            vec![vk::VideoSessionMemoryRequirementsKHR::default(); count as usize];
        // SAFETY: As above, and `requirements` has room for `count` entries.
        unsafe {
            (video.get_video_session_memory_requirements_khr)(
                device,
                self.session,
                &raw mut count,
                requirements.as_mut_ptr(),
            )
        }
        .result()
        .map_err(failed())?;
        requirements.truncate(count as usize);

        let mut bindings = Vec::with_capacity(requirements.len());
        for requirement in &requirements {
            // SAFETY: The requirements come from the session's device.
            let memory = unsafe {
                gpu.allocate(
                    requirement.memory_requirements,
                    &[
                        vk::MemoryPropertyFlags::DEVICE_LOCAL,
                        vk::MemoryPropertyFlags::empty(),
                    ],
                )
            }?;
            // INVARIANT: The memory is live and is kept until `destroy` frees it.
            self.memory.push(memory);
            bindings.push(
                vk::BindVideoSessionMemoryInfoKHR::default()
                    .memory_bind_index(requirement.memory_bind_index)
                    .memory(memory)
                    .memory_size(requirement.memory_requirements.size),
            );
        }

        // SAFETY: Each binding names memory allocated above for the bind index it goes to, of
        // the size the session asked for, and the session has no memory yet.
        unsafe {
            (video.bind_video_session_memory_khr)(
                device,
                self.session,
                bindings.len() as u32,
                bindings.as_ptr(),
            )
        }
        .result()
        .map_err(Error::vulkan("vkBindVideoSessionMemoryKHR"))
    }

    /// Creates the parameter sets of the stream and reads back how the driver encodes them.
    ///
    /// # Safety
    ///
    /// `self.session` must be a live session of `gpu` with its memory bound.
    unsafe fn create_parameters(&mut self, gpu: &Gpu) -> Result<(), Error> {
        let vui = vui();
        let sequence = [sequence_parameter_set(&vui)];
        let picture = [picture_parameter_set()];
        let sets = vk::VideoEncodeH264SessionParametersAddInfoKHR::default()
            .std_sp_ss(&sequence)
            .std_pp_ss(&picture);
        let mut h264 = vk::VideoEncodeH264SessionParametersCreateInfoKHR::default()
            .max_std_sps_count(sequence.len() as u32)
            .max_std_pps_count(picture.len() as u32)
            .parameters_add_info(&sets);
        let mut quality =
            vk::VideoEncodeQualityLevelInfoKHR::default().quality_level(QUALITY_LEVEL);
        let info = vk::VideoSessionParametersCreateInfoKHR::default()
            .video_session(self.session)
            .push_next(&mut h264)
            .push_next(&mut quality);
        let device = gpu.device.handle();

        // SAFETY: The caller guarantees the session, and `info` points to parameter sets that
        // outlive the call. `self.parameters` is null, so nothing is overwritten.
        unsafe {
            (gpu.video.fp().create_video_session_parameters_khr)(
                device,
                &raw const info,
                ptr::null(),
                &raw mut self.parameters,
            )
        }
        .result()
        .map_err(Error::vulkan("vkCreateVideoSessionParametersKHR"))?;

        let mut h264 = vk::VideoEncodeH264SessionParametersGetInfoKHR::default()
            .write_std_sps(true)
            .write_std_pps(true)
            .std_sps_id(u32::from(PARAMETER_SET_ID))
            .std_pps_id(u32::from(PARAMETER_SET_ID));
        let info = vk::VideoEncodeSessionParametersGetInfoKHR::default()
            .video_session_parameters(self.parameters)
            .push_next(&mut h264);
        let get = gpu
            .video_encode
            .fp()
            .get_encoded_video_session_parameters_khr;
        let failed = || Error::vulkan("vkGetEncodedVideoSessionParametersKHR");

        let mut size = 0;
        // SAFETY: The parameters object was created above and holds both sets asked for. A
        // null buffer asks for the size only, and the feedback structure is optional.
        unsafe {
            get(
                device,
                &raw const info,
                ptr::null_mut(),
                &raw mut size,
                ptr::null_mut(),
            )
        }
        .result()
        .map_err(failed())?;
        self.parameter_sets = vec![0; size];
        // SAFETY: As above, and the buffer has room for `size` bytes.
        unsafe {
            get(
                device,
                &raw const info,
                ptr::null_mut(),
                &raw mut size,
                self.parameter_sets.as_mut_ptr().cast(),
            )
        }
        .result()
        .map_err(failed())?;
        // INVARIANT: The bytes are what the driver wrote for `self.parameters`.
        self.parameter_sets.truncate(size);
        Ok(())
    }

    /// Destroys the session and frees its memory. Safe to call on a partly created or null
    /// session.
    ///
    /// # Safety
    ///
    /// `gpu` must be the one the session was created on, and it must be done using the
    /// session.
    pub(super) unsafe fn destroy(&mut self, gpu: &Gpu) {
        let video = gpu.video.fp();
        let device = gpu.device.handle();
        // SAFETY: By the type invariant each handle is null, which these commands accept, or a
        // live object of the caller's device, which is idle. The parameters go before the
        // session they belong to, and the memory after the session bound to it.
        unsafe {
            (video.destroy_video_session_parameters_khr)(device, self.parameters, ptr::null());
            (video.destroy_video_session_khr)(device, self.session, ptr::null());
            for &memory in &self.memory {
                gpu.device.free_memory(memory, None);
            }
        }
        *self = Self::null();
    }
}

/// Returns the video usability information of the stream (annex E): what its colours mean and
/// how fast it nominally runs.
fn vui() -> StdVideoH264SequenceParameterSetVui {
    let mut flags = StdVideoH264SpsVuiFlags {
        _bitfield_align_1: [],
        _bitfield_1: __BindgenBitfieldUnit::new([0; 2]),
        __bindgen_padding_0: 0,
    };
    flags.set_video_signal_type_present_flag(1);
    flags.set_video_full_range_flag(u32::from(stream::FULL_RANGE));
    flags.set_color_description_present_flag(1);
    flags.set_timing_info_present_flag(1);
    // `bitstream_restriction_flag` stays unset, though it could tell a decoder that pictures
    // need no reordering. Mesa writes the rest of that structure as zeros, which would also
    // declare that no motion vector is longer than a quarter of a sample. A stream whose
    // picture order count is of type 2 already says that it is shown in decoding order.

    StdVideoH264SequenceParameterSetVui {
        flags,
        aspect_ratio_idc: StdVideoH264AspectRatioIdc_STD_VIDEO_H264_ASPECT_RATIO_IDC_UNSPECIFIED,
        sar_width: 0,
        sar_height: 0,
        video_format: VIDEO_FORMAT_UNSPECIFIED,
        colour_primaries: stream::COLOR_PRIMARIES,
        transfer_characteristics: stream::TRANSFER_CHARACTERISTICS,
        matrix_coefficients: stream::MATRIX_COEFFICIENTS,
        // The rate is nominal: `fixed_frame_rate_flag` is unset, and the file carries the time
        // of each picture.
        num_units_in_tick: 1,
        time_scale: TICKS_PER_FRAME * stream::FRAMES_PER_SECOND,
        max_num_reorder_frames: 0,
        max_dec_frame_buffering: 0,
        chroma_sample_loc_type_top_field: 0,
        chroma_sample_loc_type_bottom_field: 0,
        reserved1: 0,
        pHrdParameters: ptr::null(),
    }
}

/// Returns the sequence parameter set of the stream (clause 7.4.2.1.1), which points to `vui`.
fn sequence_parameter_set(
    vui: &StdVideoH264SequenceParameterSetVui,
) -> StdVideoH264SequenceParameterSet {
    let mut flags = StdVideoH264SpsFlags {
        _bitfield_align_1: [],
        _bitfield_1: __BindgenBitfieldUnit::new([0; 2]),
        __bindgen_padding_0: 0,
    };
    // Frames only, no fields, which level 5.1 demands together with 8x8 direct inference
    // (table A-4).
    flags.set_frame_mbs_only_flag(1);
    flags.set_direct_8x8_inference_flag(1);
    flags.set_vui_parameters_present_flag(1);

    StdVideoH264SequenceParameterSet {
        flags,
        profile_idc: StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_HIGH,
        level_idc: LEVEL,
        chroma_format_idc: StdVideoH264ChromaFormatIdc_STD_VIDEO_H264_CHROMA_FORMAT_IDC_420,
        seq_parameter_set_id: PARAMETER_SET_ID,
        bit_depth_luma_minus8: 0,
        bit_depth_chroma_minus8: 0,
        log2_max_frame_num_minus4: LOG2_MAX_FRAME_NUM_MINUS4,
        // Type 2 (clause 8.2.1.3): pictures are shown in the order they are decoded, so the
        // slices carry no order count and a decoder holds no picture back.
        pic_order_cnt_type: StdVideoH264PocType_STD_VIDEO_H264_POC_TYPE_2,
        offset_for_non_ref_pic: 0,
        offset_for_top_to_bottom_field: 0,
        log2_max_pic_order_cnt_lsb_minus4: 0,
        num_ref_frames_in_pic_order_cnt_cycle: 0,
        max_num_ref_frames: ACTIVE_REFERENCES as u8,
        reserved1: 0,
        pic_width_in_mbs_minus1: stream::WIDTH / MACROBLOCK - 1,
        pic_height_in_map_units_minus1: stream::HEIGHT / MACROBLOCK - 1,
        frame_crop_left_offset: 0,
        frame_crop_right_offset: 0,
        frame_crop_top_offset: 0,
        frame_crop_bottom_offset: 0,
        reserved2: 0,
        pOffsetForRefFrame: ptr::null(),
        pScalingLists: ptr::null(),
        pSequenceParameterSetVui: vui,
    }
}

/// Returns the picture parameter set of the stream (clause 7.4.2.2).
fn picture_parameter_set() -> StdVideoH264PictureParameterSet {
    let mut flags = StdVideoH264PpsFlags {
        _bitfield_align_1: [],
        _bitfield_1: __BindgenBitfieldUnit::new([0; 1]),
        __bindgen_padding_0: [0; 3],
    };
    // The tools that set the High profile apart: CABAC and the 8x8 transform. The driver
    // clears what its hardware lacks, which is why the stream's parameter sets are read back.
    flags.set_entropy_coding_mode_flag(1);
    flags.set_transform_8x8_mode_flag(1);
    // Lets each slice say how it is deblocked, which the driver's slice headers do.
    flags.set_deblocking_filter_control_present_flag(1);

    StdVideoH264PictureParameterSet {
        flags,
        seq_parameter_set_id: PARAMETER_SET_ID,
        pic_parameter_set_id: PARAMETER_SET_ID,
        num_ref_idx_l0_default_active_minus1: (ACTIVE_REFERENCES - 1) as u8,
        num_ref_idx_l1_default_active_minus1: 0,
        weighted_bipred_idc:
            StdVideoH264WeightedBipredIdc_STD_VIDEO_H264_WEIGHTED_BIPRED_IDC_DEFAULT,
        pic_init_qp_minus26: 0,
        pic_init_qs_minus26: 0,
        chroma_qp_index_offset: 0,
        second_chroma_qp_index_offset: 0,
        pScalingLists: ptr::null(),
    }
}
