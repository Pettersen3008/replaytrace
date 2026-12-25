// SPDX-License-Identifier: MIT

//! The video profile, and what the driver can do with it.
//!
//! A video profile says what an encoder makes from what: here H.264 High, 8-bit 4:2:0, tuned for
//! low latency, from RGB pictures. The capability and format queries, the images, the bitstream
//! buffer, the query pool and the session each have to name the same profile.

use ash::vk::{
    self,
    native::StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_HIGH, //
};

use super::{
    Error,
    device::Gpu,
    session,
    valve, //
};
use crate::stream;

/// The tuning modes to ask for, best first.
///
/// Both tell the driver to hand each picture back as soon as it can. On the Radeon RX 9070 XT
/// that matters to the game, not to the recorder: Mesa issue reports describe frame-time spikes
/// in a game while the encoder runs in its default mode.
const TUNING_MODES: [vk::VideoEncodeTuningModeKHR; 2] = [
    vk::VideoEncodeTuningModeKHR::ULTRA_LOW_LATENCY,
    vk::VideoEncodeTuningModeKHR::LOW_LATENCY,
];

/// The format of the pictures the encoder is given.
pub(super) const SOURCE_FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;

/// Slots the session needs for decoded pictures: the one being encoded and the one before it,
/// which it is predicted from.
pub(super) const DPB_SLOTS: u32 = 2;
/// Pictures one picture is predicted from.
pub(super) const ACTIVE_REFERENCES: u32 = 1;

/// Calls `function` with the profile for `tuning`.
///
/// The profile is a chain of four structures that point at each other, so it exists for the
/// length of a call and is not kept.
pub(super) fn with_profile<R>(
    tuning: vk::VideoEncodeTuningModeKHR,
    function: impl FnOnce(&vk::VideoProfileInfoKHR<'_>) -> R,
) -> R {
    let mut h264 = vk::VideoEncodeH264ProfileInfoKHR::default()
        .std_profile_idc(StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_HIGH);
    let mut usage = vk::VideoEncodeUsageInfoKHR::default()
        .video_usage_hints(vk::VideoEncodeUsageFlagsKHR::RECORDING)
        .video_content_hints(vk::VideoEncodeContentFlagsKHR::RENDERED)
        .tuning_mode(tuning);
    let mut rgb_conversion = valve::VideoEncodeProfileRgbConversionInfoVALVE {
        perform_encode_rgb_conversion: vk::TRUE,
        ..Default::default()
    };
    let profile = vk::VideoProfileInfoKHR::default()
        .video_codec_operation(vk::VideoCodecOperationFlagsKHR::ENCODE_H264)
        .chroma_subsampling(vk::VideoChromaSubsamplingFlagsKHR::TYPE_420)
        .luma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
        .chroma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
        .push_next(&mut h264)
        .push_next(&mut usage)
        .push_next(&mut rgb_conversion);

    function(&profile)
}

/// What the encoder has to know of the driver's limits for the profile.
pub(super) struct Capabilities {
    /// The version of the H.264 structures the driver was built with, which the session names.
    pub(super) std_header_version: vk::ExtensionProperties,
    /// What the size of the bitstream buffer has to be a multiple of.
    pub(super) bitstream_size_alignment: vk::DeviceSize,
}

impl Capabilities {
    /// Asks the driver what it can do with `profile` and checks that it is enough for the
    /// stream. The error says what is not. `None` means the driver does not have the profile
    /// at all.
    ///
    /// # Safety
    ///
    /// `profile` must head a valid chain, as [`with_profile`] makes it.
    unsafe fn query(
        gpu: &Gpu,
        profile: &vk::VideoProfileInfoKHR<'_>,
    ) -> Result<Option<Self>, Error> {
        let mut encode = vk::VideoEncodeCapabilitiesKHR::default();
        let mut h264 = vk::VideoEncodeH264CapabilitiesKHR::default();
        let mut rgb = valve::VideoEncodeRgbConversionCapabilitiesVALVE::default();
        let mut general = vk::VideoCapabilitiesKHR::default()
            .push_next(&mut encode)
            .push_next(&mut h264)
            .push_next(&mut rgb);
        let get = gpu
            .video_instance
            .fp()
            .get_physical_device_video_capabilities_khr;
        // SAFETY: By the invariant of `Gpu` the physical device is live and has the extensions
        // of every structure in the two chains. The caller guarantees the profile.
        let result = unsafe { get(gpu.physical_device, profile, &raw mut general) };

        let unsupported = |what: String| Error::Unsupported(format!("{} {what}", gpu.name));
        match result {
            vk::Result::SUCCESS => {}
            // The ways a driver says that it does not have a profile (Vulkan specification,
            // "Video Profiles").
            vk::Result::ERROR_VIDEO_PROFILE_OPERATION_NOT_SUPPORTED_KHR
            | vk::Result::ERROR_VIDEO_PROFILE_FORMAT_NOT_SUPPORTED_KHR
            | vk::Result::ERROR_VIDEO_PICTURE_LAYOUT_NOT_SUPPORTED_KHR
            | vk::Result::ERROR_VIDEO_PROFILE_CODEC_NOT_SUPPORTED_KHR => return Ok(None),
            failure => {
                return Err(Error::vulkan("vkGetPhysicalDeviceVideoCapabilitiesKHR")(
                    failure,
                ));
            }
        }
        let (std_header_version, bitstream_size_alignment, largest, dpb_slots, references) = (
            general.std_header_version,
            general.min_bitstream_buffer_size_alignment,
            general.max_coded_extent,
            general.max_dpb_slots,
            general.max_active_reference_pictures,
        );

        if largest.width < stream::WIDTH || largest.height < stream::HEIGHT {
            return Err(unsupported(format!(
                "encodes pictures of up to {}x{}, not {}x{}",
                largest.width,
                largest.height,
                stream::WIDTH,
                stream::HEIGHT
            )));
        }
        if dpb_slots < DPB_SLOTS
            || references < ACTIVE_REFERENCES
            || h264.max_p_picture_l0_reference_count < ACTIVE_REFERENCES
        {
            return Err(unsupported(
                "cannot predict a picture from the one before it".into(),
            ));
        }
        // Such a driver wants `VkVideoEncodeH264GopRemainingFrameInfoKHR` each time coding begins.
        if h264.requires_gop_remaining_frames == vk::TRUE {
            return Err(unsupported(
                "has to be told how many pictures are left until the next keyframe".into(),
            ));
        }
        if !encode
            .rate_control_modes
            .contains(vk::VideoEncodeRateControlModeFlagsKHR::VBR)
        {
            return Err(unsupported("has no variable bitrate rate control".into()));
        }
        // A driver that states no limit reports zero.
        if encode.max_bitrate != 0 && encode.max_bitrate < stream::MAX_BITRATE {
            return Err(unsupported(format!(
                "encodes at up to {} bit/s, not {}",
                encode.max_bitrate,
                stream::MAX_BITRATE
            )));
        }
        if h264.max_level_idc < session::LEVEL {
            return Err(unsupported("does not encode H.264 level 5.1".into()));
        }
        // The stream is BT.709 in narrow range, and says nothing about where its chroma samples
        // sit, which makes a decoder assume them level with the left luma sample of each pair and
        // midway between the two rows (H.264 figure E-1, the default location).
        let converts = rgb
            .rgb_models
            .contains(valve::VideoEncodeRgbModelConversionFlagsVALVE::YCBCR_709)
            && rgb
                .rgb_ranges
                .contains(valve::VideoEncodeRgbRangeCompressionFlagsVALVE::NARROW_RANGE)
            && rgb
                .x_chroma_offsets
                .contains(valve::VideoEncodeRgbChromaOffsetFlagsVALVE::COSITED_EVEN)
            && rgb
                .y_chroma_offsets
                .contains(valve::VideoEncodeRgbChromaOffsetFlagsVALVE::MIDPOINT);
        if !converts {
            return Err(unsupported(
                "does not convert RGB to narrow range BT.709".into(),
            ));
        }

        Ok(Some(Self {
            std_header_version,
            bitstream_size_alignment,
        }))
    }
}

/// Returns the first of the tuning modes the driver has the profile for, and what the driver
/// can do with that profile.
///
/// Only a profile the driver does not have leads to the next mode. One it has, but with which
/// it cannot encode the stream, is the error to report: the next mode would replace the reason
/// with its own.
pub(super) fn choose(gpu: &Gpu) -> Result<(vk::VideoEncodeTuningModeKHR, Capabilities), Error> {
    for tuning in TUNING_MODES {
        let capabilities = with_profile(tuning, |profile| {
            // SAFETY: `with_profile` made the profile.
            unsafe { Capabilities::query(gpu, profile) }
        })?;
        if let Some(capabilities) = capabilities {
            return Ok((tuning, capabilities));
        }
    }
    Err(Error::Unsupported(format!(
        "{} does not encode H.264 High from RGB pictures with low latency",
        gpu.name
    )))
}

/// Returns how to create an image the encoder uses for `usage`, in `format` if one is given and
/// in the driver's first choice otherwise. `None` means the driver takes no such image.
///
/// # Safety
///
/// `profile` must head a valid chain, as [`with_profile`] makes it.
pub(super) unsafe fn image_format(
    gpu: &Gpu,
    profile: &vk::VideoProfileInfoKHR<'_>,
    usage: vk::ImageUsageFlags,
    format: Option<vk::Format>,
) -> Result<Option<vk::VideoFormatPropertiesKHR<'static>>, Error> {
    let mut profiles =
        vk::VideoProfileListInfoKHR::default().profiles(core::slice::from_ref(profile));
    let info = vk::PhysicalDeviceVideoFormatInfoKHR::default()
        .image_usage(usage)
        .push_next(&mut profiles);
    let get = gpu
        .video_instance
        .fp()
        .get_physical_device_video_format_properties_khr;
    let failed = Error::vulkan("vkGetPhysicalDeviceVideoFormatPropertiesKHR");

    let mut count = 0;
    // SAFETY: By the invariant of `Gpu` the physical device is live and has the video
    // extensions. The caller guarantees the profile. A null array asks for the count only.
    let result = unsafe {
        get(
            gpu.physical_device,
            &raw const info,
            &raw mut count,
            core::ptr::null_mut(),
        )
    };
    // A driver may answer that it has no format for the usage instead of listing none.
    if result == vk::Result::ERROR_IMAGE_USAGE_NOT_SUPPORTED_KHR {
        return Ok(None);
    }
    result.result().map_err(failed)?;

    let mut formats = vec![vk::VideoFormatPropertiesKHR::default(); count as usize];
    // SAFETY: As above, and `formats` has room for `count` entries.
    unsafe {
        get(
            gpu.physical_device,
            &raw const info,
            &raw mut count,
            formats.as_mut_ptr(),
        )
    }
    .result()
    .map_err(Error::vulkan("vkGetPhysicalDeviceVideoFormatPropertiesKHR"))?;
    formats.truncate(count as usize);

    Ok(formats.into_iter().find(|properties| {
        properties.image_tiling == vk::ImageTiling::OPTIMAL
            && format.is_none_or(|format| properties.format == format)
    }))
}
