// SPDX-License-Identifier: MIT

//! `VK_VALVE_video_encode_rgb_conversion`, which the released `ash` 0.38 does not know.
//!
//! With this extension a video encoder takes RGB pictures and converts them to Y′CbCr itself,
//! so the recorder needs no conversion pass of its own.
//!
//! Every name, value and member order here is from the Vulkan registry, `xml/vk.xml` in
//! <https://github.com/KhronosGroup/Vulkan-Docs>, where the extension has the number 391. The
//! names are those of the registry in the form `ash` gives them: without the `Vk` and `VK_`
//! prefixes, and members in snake case. Of the bits of each flags type only the ones the encoder
//! uses are declared.

use core::{
    ffi::{
        CStr,
        c_void, //
    },
    ptr, //
};

use ash::vk;

/// `VK_VALVE_VIDEO_ENCODE_RGB_CONVERSION_EXTENSION_NAME`.
pub(super) const NAME: &CStr = c"VK_VALVE_video_encode_rgb_conversion";

/// The number of the extension: `number="391"` of its `<extension>` element.
const EXTENSION_NUMBER: i32 = 391;
/// The first value extensions may give an enumerant ("Assigning extension token values" in the
/// Vulkan style guide).
const EXTENSION_VALUE_BASE: i32 = 1_000_000_000;
/// The number of values set aside for each extension (same place).
const EXTENSION_VALUE_RANGE: i32 = 1000;

/// Returns the `VkStructureType` that the extension declares with `offset`.
const fn structure_type(offset: i32) -> vk::StructureType {
    vk::StructureType::from_raw(
        EXTENSION_VALUE_BASE + (EXTENSION_NUMBER - 1) * EXTENSION_VALUE_RANGE + offset,
    )
}

/// `VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VIDEO_ENCODE_RGB_CONVERSION_FEATURES_VALVE`, offset 0.
const PHYSICAL_DEVICE_VIDEO_ENCODE_RGB_CONVERSION_FEATURES_VALVE: vk::StructureType =
    structure_type(0);
/// `VK_STRUCTURE_TYPE_VIDEO_ENCODE_RGB_CONVERSION_CAPABILITIES_VALVE`, offset 1.
const VIDEO_ENCODE_RGB_CONVERSION_CAPABILITIES_VALVE: vk::StructureType = structure_type(1);
/// `VK_STRUCTURE_TYPE_VIDEO_ENCODE_PROFILE_RGB_CONVERSION_INFO_VALVE`, offset 2.
const VIDEO_ENCODE_PROFILE_RGB_CONVERSION_INFO_VALVE: vk::StructureType = structure_type(2);
/// `VK_STRUCTURE_TYPE_VIDEO_ENCODE_SESSION_RGB_CONVERSION_CREATE_INFO_VALVE`, offset 3.
const VIDEO_ENCODE_SESSION_RGB_CONVERSION_CREATE_INFO_VALVE: vk::StructureType = structure_type(3);

/// Declares a `VkFlags` type of the extension and its bits.
macro_rules! flags {
    (
        $(#[$type_doc:meta])*
        $name:ident {
            $($(#[$bit_doc:meta])* $bit:ident = $position:literal,)*
        }
    ) => {
        $(#[$type_doc])*
        #[repr(transparent)]
        #[derive(Clone, Copy, Default, PartialEq, Eq)]
        pub(super) struct $name(vk::Flags);

        impl $name {
            $($(#[$bit_doc])* pub(super) const $bit: Self = Self(1 << $position);)*

            /// Tells whether every bit of `other` is set in `self`.
            pub(super) const fn contains(self, other: Self) -> bool {
                self.0 & other.0 == other.0
            }
        }
    };
}

flags! {
    /// `VkVideoEncodeRgbModelConversionFlagsVALVE`: the matrices that turn RGB into Y′CbCr.
    VideoEncodeRgbModelConversionFlagsVALVE {
        /// `VK_VIDEO_ENCODE_RGB_MODEL_CONVERSION_YCBCR_709_BIT_VALVE`, bit 2.
        YCBCR_709 = 2,
    }
}

flags! {
    /// `VkVideoEncodeRgbRangeCompressionFlagsVALVE`: the ranges the Y′CbCr values may span.
    VideoEncodeRgbRangeCompressionFlagsVALVE {
        /// `VK_VIDEO_ENCODE_RGB_RANGE_COMPRESSION_NARROW_RANGE_BIT_VALVE`, bit 1.
        NARROW_RANGE = 1,
    }
}

flags! {
    /// `VkVideoEncodeRgbChromaOffsetFlagsVALVE`: where a chroma sample sits among the luma
    /// samples it belongs to, along one axis.
    VideoEncodeRgbChromaOffsetFlagsVALVE {
        /// `VK_VIDEO_ENCODE_RGB_CHROMA_OFFSET_COSITED_EVEN_BIT_VALVE`, bit 0.
        COSITED_EVEN = 0,
        /// `VK_VIDEO_ENCODE_RGB_CHROMA_OFFSET_MIDPOINT_BIT_VALVE`, bit 1.
        MIDPOINT = 1,
    }
}

/// `VkPhysicalDeviceVideoEncodeRgbConversionFeaturesVALVE`.
#[repr(C)]
pub(super) struct PhysicalDeviceVideoEncodeRgbConversionFeaturesVALVE {
    pub(super) s_type: vk::StructureType,
    pub(super) p_next: *mut c_void,
    pub(super) video_encode_rgb_conversion: vk::Bool32,
}

impl Default for PhysicalDeviceVideoEncodeRgbConversionFeaturesVALVE {
    fn default() -> Self {
        Self {
            s_type: PHYSICAL_DEVICE_VIDEO_ENCODE_RGB_CONVERSION_FEATURES_VALVE,
            p_next: ptr::null_mut(),
            video_encode_rgb_conversion: vk::FALSE,
        }
    }
}

// SAFETY: The registry names `VkPhysicalDeviceFeatures2` in the `structextends` of the structure,
// and it starts with `sType` and `pNext`, which is what `push_next` relies on.
unsafe impl vk::ExtendsPhysicalDeviceFeatures2
    for PhysicalDeviceVideoEncodeRgbConversionFeaturesVALVE
{
}
// SAFETY: As above, for `VkDeviceCreateInfo`.
unsafe impl vk::ExtendsDeviceCreateInfo for PhysicalDeviceVideoEncodeRgbConversionFeaturesVALVE {}

/// `VkVideoEncodeRgbConversionCapabilitiesVALVE`.
#[repr(C)]
pub(super) struct VideoEncodeRgbConversionCapabilitiesVALVE {
    pub(super) s_type: vk::StructureType,
    pub(super) p_next: *mut c_void,
    pub(super) rgb_models: VideoEncodeRgbModelConversionFlagsVALVE,
    pub(super) rgb_ranges: VideoEncodeRgbRangeCompressionFlagsVALVE,
    pub(super) x_chroma_offsets: VideoEncodeRgbChromaOffsetFlagsVALVE,
    pub(super) y_chroma_offsets: VideoEncodeRgbChromaOffsetFlagsVALVE,
}

impl Default for VideoEncodeRgbConversionCapabilitiesVALVE {
    fn default() -> Self {
        Self {
            s_type: VIDEO_ENCODE_RGB_CONVERSION_CAPABILITIES_VALVE,
            p_next: ptr::null_mut(),
            rgb_models: Default::default(),
            rgb_ranges: Default::default(),
            x_chroma_offsets: Default::default(),
            y_chroma_offsets: Default::default(),
        }
    }
}

// SAFETY: The registry names `VkVideoCapabilitiesKHR` in the `structextends` of the structure,
// and it starts with `sType` and `pNext`.
unsafe impl vk::ExtendsVideoCapabilitiesKHR for VideoEncodeRgbConversionCapabilitiesVALVE {}

/// `VkVideoEncodeProfileRgbConversionInfoVALVE`.
#[repr(C)]
pub(super) struct VideoEncodeProfileRgbConversionInfoVALVE {
    pub(super) s_type: vk::StructureType,
    pub(super) p_next: *const c_void,
    pub(super) perform_encode_rgb_conversion: vk::Bool32,
}

impl Default for VideoEncodeProfileRgbConversionInfoVALVE {
    fn default() -> Self {
        Self {
            s_type: VIDEO_ENCODE_PROFILE_RGB_CONVERSION_INFO_VALVE,
            p_next: ptr::null(),
            perform_encode_rgb_conversion: vk::FALSE,
        }
    }
}

// SAFETY: The registry names `VkVideoProfileInfoKHR` in the `structextends` of the structure,
// and it starts with `sType` and `pNext`.
unsafe impl vk::ExtendsVideoProfileInfoKHR for VideoEncodeProfileRgbConversionInfoVALVE {}

/// `VkVideoEncodeSessionRgbConversionCreateInfoVALVE`.
///
/// Each member holds exactly one bit of its type.
#[repr(C)]
pub(super) struct VideoEncodeSessionRgbConversionCreateInfoVALVE {
    pub(super) s_type: vk::StructureType,
    pub(super) p_next: *const c_void,
    pub(super) rgb_model: VideoEncodeRgbModelConversionFlagsVALVE,
    pub(super) rgb_range: VideoEncodeRgbRangeCompressionFlagsVALVE,
    pub(super) x_chroma_offset: VideoEncodeRgbChromaOffsetFlagsVALVE,
    pub(super) y_chroma_offset: VideoEncodeRgbChromaOffsetFlagsVALVE,
}

impl Default for VideoEncodeSessionRgbConversionCreateInfoVALVE {
    fn default() -> Self {
        Self {
            s_type: VIDEO_ENCODE_SESSION_RGB_CONVERSION_CREATE_INFO_VALVE,
            p_next: ptr::null(),
            rgb_model: Default::default(),
            rgb_range: Default::default(),
            x_chroma_offset: Default::default(),
            y_chroma_offset: Default::default(),
        }
    }
}

// SAFETY: The registry names `VkVideoSessionCreateInfoKHR` in the `structextends` of the
// structure, and it starts with `sType` and `pNext`.
unsafe impl vk::ExtendsVideoSessionCreateInfoKHR
    for VideoEncodeSessionRgbConversionCreateInfoVALVE
{
}

#[cfg(test)]
mod tests {
    use core::mem::offset_of;

    use super::*;

    #[test]
    fn given_extension_number_391_when_structure_types_are_derived_then_they_are_the_headers() {
        // The values `vulkan_core.h` spells out.
        let expected = [1_000_390_000, 1_000_390_001, 1_000_390_002, 1_000_390_003];

        let derived = [
            PHYSICAL_DEVICE_VIDEO_ENCODE_RGB_CONVERSION_FEATURES_VALVE,
            VIDEO_ENCODE_RGB_CONVERSION_CAPABILITIES_VALVE,
            VIDEO_ENCODE_PROFILE_RGB_CONVERSION_INFO_VALVE,
            VIDEO_ENCODE_SESSION_RGB_CONVERSION_CREATE_INFO_VALVE,
        ];

        assert_eq!(derived.map(vk::StructureType::as_raw), expected);
    }

    #[test]
    fn given_the_c_declarations_when_layouts_are_compared_then_the_structures_match() {
        // What a C compiler makes of the declarations in `vulkan_core.h` on a 64-bit target:
        // the 4-byte `sType` at 0, the 8-byte `pNext` at 8 after padding, then 4-byte members
        // from 16 on in the order of the header, and the whole padded to a multiple of 8.
        type Features = PhysicalDeviceVideoEncodeRgbConversionFeaturesVALVE;
        type Capabilities = VideoEncodeRgbConversionCapabilitiesVALVE;
        type Profile = VideoEncodeProfileRgbConversionInfoVALVE;
        type Session = VideoEncodeSessionRgbConversionCreateInfoVALVE;

        assert_eq!(
            [
                offset_of!(Features, s_type),
                offset_of!(Features, p_next),
                offset_of!(Features, video_encode_rgb_conversion),
                size_of::<Features>(),
            ],
            [0, 8, 16, 24]
        );
        assert_eq!(
            [
                offset_of!(Capabilities, s_type),
                offset_of!(Capabilities, p_next),
                offset_of!(Capabilities, rgb_models),
                offset_of!(Capabilities, rgb_ranges),
                offset_of!(Capabilities, x_chroma_offsets),
                offset_of!(Capabilities, y_chroma_offsets),
                size_of::<Capabilities>(),
            ],
            [0, 8, 16, 20, 24, 28, 32]
        );
        assert_eq!(
            [
                offset_of!(Profile, s_type),
                offset_of!(Profile, p_next),
                offset_of!(Profile, perform_encode_rgb_conversion),
                size_of::<Profile>(),
            ],
            [0, 8, 16, 24]
        );
        assert_eq!(
            [
                offset_of!(Session, s_type),
                offset_of!(Session, p_next),
                offset_of!(Session, rgb_model),
                offset_of!(Session, rgb_range),
                offset_of!(Session, x_chroma_offset),
                offset_of!(Session, y_chroma_offset),
                size_of::<Session>(),
            ],
            [0, 8, 16, 20, 24, 28, 32]
        );
    }
}
