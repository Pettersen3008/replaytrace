// SPDX-License-Identifier: MIT

//! The encoder: the objects one picture passes through, and the work per picture.
//!
//! A picture is drawn into a buffer the CPU can write, copied to an image on the GPU, and encoded
//! from that image into a buffer the CPU can read. The copy runs on the graphics queue and the
//! encode on the video encode queue.

use core::{
    ptr::{
        self,
        NonNull, //
    },
    slice,
    time::Duration, //
};
use std::time::Instant;

use ash::vk::{
    self,
    native::{
        __BindgenBitfieldUnit,
        StdVideoEncodeH264PictureInfo,
        StdVideoEncodeH264PictureInfoFlags,
        StdVideoEncodeH264ReferenceInfo,
        StdVideoEncodeH264ReferenceInfoFlags,
        StdVideoEncodeH264ReferenceListsInfo,
        StdVideoEncodeH264ReferenceListsInfoFlags,
        StdVideoEncodeH264SliceHeader,
        StdVideoEncodeH264SliceHeaderFlags,
        StdVideoH264CabacInitIdc_STD_VIDEO_H264_CABAC_INIT_IDC_0,
        StdVideoH264DisableDeblockingFilterIdc_STD_VIDEO_H264_DISABLE_DEBLOCKING_FILTER_IDC_DISABLED,
        StdVideoH264PictureType,
        StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_IDR,
        StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_P,
        StdVideoH264SliceType_STD_VIDEO_H264_SLICE_TYPE_I,
        StdVideoH264SliceType_STD_VIDEO_H264_SLICE_TYPE_P, //
    },
};

use super::{
    Error,
    device::Gpu,
    profile::{
        self,
        Capabilities,
        DPB_SLOTS,
        SOURCE_FORMAT, //
    },
    session::{
        self,
        Session, //
    },
};
use crate::stream;

/// Bytes a pixel of [`SOURCE_FORMAT`] takes.
const SOURCE_BYTES_PER_PIXEL: u64 = 4;

/// The most bytes a macroblock of the stream takes: H.264 clause A.3.3 allows a macroblock of a
/// High profile stream 128 bits more than its samples take raw, which for 8-bit 4:2:0 is 3200
/// bits.
const MAX_MACROBLOCK_BYTES: u64 = 3200 / 8;
/// The size of the buffer a picture is encoded into, before alignment: room for the largest
/// picture the standard allows. The rate control keeps pictures far below it, and the driver
/// reports a picture that does not fit, which [`Encoder::encode`] turns into an error.
///
/// Whoever stores pictures sizes its memory by this: no picture is larger.
pub(crate) const BITSTREAM_BYTES: u64 = (stream::WIDTH / session::MACROBLOCK) as u64
    * (stream::HEIGHT / session::MACROBLOCK) as u64
    * MAX_MACROBLOCK_BYTES;

/// The slot index that binds a picture to a video coding scope without saying which slot holds
/// it, which is how the picture about to be written is named (Vulkan specification,
/// `VkVideoBeginCodingInfoKHR`).
const NO_SLOT: i32 = -1;
/// `STD_VIDEO_H264_NO_REFERENCE_PICTURE` of `vulkan_video_codec_h264std.h`: the entry of a
/// reference list that names no picture.
const NO_REFERENCE_PICTURE: u8 = 0xFF;
/// Entries in a reference list: `STD_VIDEO_H264_MAX_NUM_LIST_REF` of the same header.
const REFERENCE_LIST_LEN: usize = 32;

/// What the picture order count grows by from one frame to the next when it is of type 2
/// (H.264 clause 8.2.1.3): a frame is two fields, each with a count of its own.
const ORDER_COUNTS_PER_FRAME: u32 = 2;

/// How many values `idr_pic_id` has: H.264 clause 7.4.3 gives it the range 0 to 65535.
const IDR_PIC_IDS: u64 = 65536;

/// The query that reports where the driver put a picture's bytes, and its only query pool entry.
const FEEDBACK_QUERY: u32 = 0;

/// How long to wait for the GPU to finish a picture before giving up, in nanoseconds. A picture
/// takes milliseconds; a wait this long means the GPU hangs.
const GPU_TIMEOUT_NS: u64 = 10_000_000_000;

/// The range of an image with one colour layer and no mip levels below the first, starting at
/// layer 0.
const fn color_layers(layer_count: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count,
    }
}

/// What the driver reports about an encoded picture, in the layout of a video encode feedback
/// query with both feedback flags and the status (Vulkan specification, "Video Encode Feedback
/// Queries").
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Feedback {
    /// Where the picture starts in the bitstream buffer.
    offset: u32,
    /// How many bytes it takes.
    bytes_written: u32,
    /// A `VkQueryResultStatusKHR`: whether the picture was encoded.
    status: i32,
}

/// An image with its memory and a view of all its layers.
///
/// # Invariants
///
/// Each handle is null or a live object of the device the image was created on.
struct Image {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}

impl Image {
    /// An image that holds nothing, which [`Image::destroy`] accepts.
    const fn null() -> Self {
        // INVARIANT: Every handle is null.
        Self {
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
        }
    }

    /// Creates the image, its memory and its view. On failure, the ones already created stay in
    /// `self`.
    ///
    /// # Safety
    ///
    /// `self` must hold nothing, and `info` must describe an image `gpu` can create.
    unsafe fn fill(&mut self, gpu: &Gpu, info: &vk::ImageCreateInfo<'_>) -> Result<(), Error> {
        let device = &gpu.device;
        // SAFETY: By the invariant of `Gpu` the device is live, and the caller guarantees the
        // image. The handles are created in the order in which each needs the one before, and
        // `self` held none of them.
        unsafe {
            self.image = device
                .create_image(info, None)
                .map_err(Error::vulkan("vkCreateImage"))?;
            self.memory = gpu.allocate(
                device.get_image_memory_requirements(self.image),
                &[
                    vk::MemoryPropertyFlags::DEVICE_LOCAL,
                    vk::MemoryPropertyFlags::empty(),
                ],
            )?;
            device
                .bind_image_memory(self.image, self.memory, 0)
                .map_err(Error::vulkan("vkBindImageMemory"))?;

            let view_type = if info.array_layers == 1 {
                vk::ImageViewType::TYPE_2D
            } else {
                vk::ImageViewType::TYPE_2D_ARRAY
            };
            let view = vk::ImageViewCreateInfo::default()
                .image(self.image)
                .view_type(view_type)
                .format(info.format)
                .subresource_range(color_layers(info.array_layers));
            self.view = device
                .create_image_view(&view, None)
                .map_err(Error::vulkan("vkCreateImageView"))?;
        }
        Ok(())
    }

    /// Destroys what the image holds.
    ///
    /// # Safety
    ///
    /// `gpu` must be the one the image was created on, and it must be done using the image.
    unsafe fn destroy(&mut self, gpu: &Gpu) {
        // SAFETY: By the type invariant each handle is null, which these commands accept, or a
        // live object of the caller's device, which is idle.
        unsafe {
            gpu.device.destroy_image_view(self.view, None);
            gpu.device.destroy_image(self.image, None);
            gpu.device.free_memory(self.memory, None);
        }
        *self = Self::null();
    }
}

/// A buffer whose memory the CPU reads and writes.
///
/// # Invariants
///
/// - `buffer` and `memory` are null or live objects of the device the buffer was created on.
/// - `mapped` points to `size` initialised bytes, which stay mapped until `destroy`. The GPU
///   reads and writes them only while a command the encoder submitted runs.
struct HostBuffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: NonNull<u8>,
    size: usize,
}

impl HostBuffer {
    /// A buffer that holds nothing, which [`HostBuffer::destroy`] accepts.
    const fn null() -> Self {
        // INVARIANT: Both handles are null, and a dangling pointer points to zero bytes.
        Self {
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            mapped: NonNull::dangling(),
            size: 0,
        }
    }

    /// Creates the buffer and maps its memory. On failure, what was already created stays in
    /// `self`.
    ///
    /// # Safety
    ///
    /// `self` must hold nothing, and `info` must describe a buffer `gpu` can create.
    unsafe fn fill(&mut self, gpu: &Gpu, info: &vk::BufferCreateInfo<'_>) -> Result<(), Error> {
        let device = &gpu.device;
        // Memory the CPU caches is the kind to read from: reading memory it does not cache is
        // slow, and one of the two buffers is read each frame. All of it has to be coherent,
        // since nothing here flushes.
        let coherent =
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let preferences = [coherent | vk::MemoryPropertyFlags::HOST_CACHED, coherent];
        let size = usize::try_from(info.size).map_err(|_| {
            Error::Unsupported(
                "a buffer of the encoder is larger than this machine addresses".into(),
            )
        })?;

        // SAFETY: By the invariant of `Gpu` the device is live, and the caller guarantees the
        // buffer. The handles are created in the order in which each needs the one before, and
        // `self` held none of them. The memory is host visible and not mapped yet.
        let mapped = unsafe {
            self.buffer = device
                .create_buffer(info, None)
                .map_err(Error::vulkan("vkCreateBuffer"))?;
            self.memory = gpu.allocate(
                device.get_buffer_memory_requirements(self.buffer),
                &preferences,
            )?;
            device
                .bind_buffer_memory(self.buffer, self.memory, 0)
                .map_err(Error::vulkan("vkBindBufferMemory"))?;
            device
                .map_memory(self.memory, 0, info.size, vk::MemoryMapFlags::empty())
                .map_err(Error::vulkan("vkMapMemory"))?
        };
        let Some(mapped) = NonNull::new(mapped.cast::<u8>()) else {
            return Err(Error::Vulkan {
                command: "vkMapMemory",
                result: vk::Result::ERROR_MEMORY_MAP_FAILED,
            });
        };
        // SAFETY: The mapping is `info.size` bytes long, which is `size`, and nothing else uses
        // it yet.
        unsafe { mapped.write_bytes(0, size) };

        // INVARIANT: The bytes were mapped and initialised above, and freeing the memory in
        // `destroy` is all that unmaps them.
        self.mapped = mapped;
        self.size = size;
        Ok(())
    }

    /// Destroys the buffer and frees its memory, which unmaps it.
    ///
    /// # Safety
    ///
    /// `gpu` must be the one the buffer was created on, and it must be done using the buffer.
    unsafe fn destroy(&mut self, gpu: &Gpu) {
        // SAFETY: By the type invariant each handle is null, which these commands accept, or a
        // live object of the caller's device, which is idle. Nothing borrows the mapped bytes,
        // since `self` is borrowed mutably.
        unsafe {
            gpu.device.destroy_buffer(self.buffer, None);
            gpu.device.free_memory(self.memory, None);
        }
        *self = Self::null();
    }
}

/// Everything the encoder creates on the device.
///
/// # Invariants
///
/// Each handle is null or a live object of the device the objects were created on, and each
/// command buffer is null or one of the pool next to it.
struct Objects {
    session: Session,
    /// The picture to encode, in [`SOURCE_FORMAT`].
    source: Image,
    /// The decoded pictures the encoder predicts from, one array layer per slot.
    reference: Image,
    /// Where the CPU draws a picture, before it is copied to `source`.
    staging: HostBuffer,
    /// Where the driver writes an encoded picture.
    bitstream: HostBuffer,
    /// The pool of the one query that reports where in `bitstream` the picture is.
    feedback: vk::QueryPool,
    upload_pool: vk::CommandPool,
    upload_commands: vk::CommandBuffer,
    encode_pool: vk::CommandPool,
    encode_commands: vk::CommandBuffer,
    /// Signalled when the commands submitted last have run.
    done: vk::Fence,
}

impl Objects {
    /// Objects that hold nothing, which [`Objects::destroy`] accepts.
    const fn null() -> Self {
        // INVARIANT: Every handle is null.
        Self {
            session: Session::null(),
            source: Image::null(),
            reference: Image::null(),
            staging: HostBuffer::null(),
            bitstream: HostBuffer::null(),
            feedback: vk::QueryPool::null(),
            upload_pool: vk::CommandPool::null(),
            upload_commands: vk::CommandBuffer::null(),
            encode_pool: vk::CommandPool::null(),
            encode_commands: vk::CommandBuffer::null(),
            done: vk::Fence::null(),
        }
    }

    /// Creates every object, for the stream encoded with `profile`. On failure, the ones
    /// already created stay in `self`.
    ///
    /// # Safety
    ///
    /// `self` must hold nothing, `profile` must head a valid chain, as
    /// [`profile::with_profile`] makes it, and `capabilities` must be what the driver of `gpu`
    /// reported for that profile.
    unsafe fn fill(
        &mut self,
        gpu: &Gpu,
        profile: &vk::VideoProfileInfoKHR<'_>,
        capabilities: &Capabilities,
    ) -> Result<(), Error> {
        let unsupported = |what: &str| Error::Unsupported(format!("{} {what}", gpu.name));
        let extent = vk::Extent3D {
            width: stream::WIDTH,
            height: stream::HEIGHT,
            depth: 1,
        };
        let source_usage =
            vk::ImageUsageFlags::VIDEO_ENCODE_SRC_KHR | vk::ImageUsageFlags::TRANSFER_DST;
        let reference_usage = vk::ImageUsageFlags::VIDEO_ENCODE_DPB_KHR;

        // SAFETY: The caller guarantees the profile.
        let (source_format, reference_format) = unsafe {
            (
                profile::image_format(gpu, profile, source_usage, Some(SOURCE_FORMAT))?,
                profile::image_format(gpu, profile, reference_usage, None)?,
            )
        };
        if source_format.is_none() {
            return Err(unsupported("does not encode from BGRA pictures"));
        }
        let Some(reference_format) = reference_format else {
            return Err(unsupported(
                "names no format for the pictures it predicts from",
            ));
        };

        // SAFETY: `self` holds nothing, the caller guarantees the capabilities, and the format
        // is what the driver reported for the profile just now.
        unsafe {
            self.session
                .fill(gpu, profile, capabilities, reference_format.format)
        }?;

        let profiles = slice::from_ref(profile);
        let mut source_profiles = vk::VideoProfileListInfoKHR::default().profiles(profiles);
        let mut reference_profiles = source_profiles;
        let mut bitstream_profiles = source_profiles;
        // The copy runs on one queue family and the encode on another, with the encoder waiting
        // in between, so the image is shared and never handed over.
        //
        // The validation layer objects to the view of this image: Mesa names BGRA as the format
        // to encode from with this profile, but does not list encoding among what the format
        // is good for (`VK_FORMAT_FEATURE_VIDEO_ENCODE_INPUT_BIT_KHR`), which is where the layer
        // looks.
        let source_families = [gpu.upload_family, gpu.encode_family];
        let source = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(SOURCE_FORMAT)
            .extent(extent)
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(source_usage)
            .sharing_mode(vk::SharingMode::CONCURRENT)
            .queue_family_indices(&source_families)
            .push_next(&mut source_profiles);
        // One image with a layer per slot is what every driver takes. Separate images are an
        // optional capability.
        let reference = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(reference_format.format)
            .extent(extent)
            .mip_levels(1)
            .array_layers(DPB_SLOTS)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(reference_usage)
            .push_next(&mut reference_profiles);
        let staging = vk::BufferCreateInfo::default()
            .size(u64::from(stream::WIDTH) * u64::from(stream::HEIGHT) * SOURCE_BYTES_PER_PIXEL)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC);
        let bitstream = vk::BufferCreateInfo::default()
            .size(BITSTREAM_BYTES.next_multiple_of(capabilities.bitstream_size_alignment.max(1)))
            .usage(vk::BufferUsageFlags::VIDEO_ENCODE_DST_KHR)
            .push_next(&mut bitstream_profiles);

        // SAFETY: `self` holds nothing. The driver named both image formats for these usages
        // and this profile, and the profile lists stay valid for the calls.
        unsafe {
            self.source.fill(gpu, &source)?;
            self.reference.fill(gpu, &reference)?;
            self.staging.fill(gpu, &staging)?;
            self.bitstream.fill(gpu, &bitstream)?;
        }

        let mut feedback = vk::QueryPoolVideoEncodeFeedbackCreateInfoKHR::default()
            .encode_feedback_flags(
                vk::VideoEncodeFeedbackFlagsKHR::BITSTREAM_BUFFER_OFFSET
                    | vk::VideoEncodeFeedbackFlagsKHR::BITSTREAM_BYTES_WRITTEN,
            );
        let mut query_pool = vk::QueryPoolCreateInfo::default()
            .query_type(vk::QueryType::VIDEO_ENCODE_FEEDBACK_KHR)
            .query_count(1);
        // The pool has to name the very profile of the session, so the whole chain goes in,
        // with the RGB conversion. The registry forgets to let that structure extend a query
        // pool, which the validation layer reports once here. Leaving it out is worse: then the
        // layer reports a profile that differs from the session's, for every picture.
        //
        // The two links are set by hand because `push_next` writes to the last structure of
        // what it adds, and the profile's chain is borrowed, not ours to write to.
        feedback.p_next = ptr::from_ref(profile).cast();
        query_pool.p_next = ptr::from_ref(&feedback).cast();

        let device = &gpu.device;
        // SAFETY: By the invariant of `Gpu` the device is live with the video extensions and
        // both queue families. `self` holds none of the handles yet, every structure is fully
        // initialised, and the chain of `query_pool` stays valid for the call.
        unsafe {
            self.feedback = device
                .create_query_pool(&query_pool, None)
                .map_err(Error::vulkan("vkCreateQueryPool"))?;
            (self.upload_pool, self.upload_commands) = commands(device, gpu.upload_family)?;
            (self.encode_pool, self.encode_commands) = commands(device, gpu.encode_family)?;
            self.done = device
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(Error::vulkan("vkCreateFence"))?;
        }
        Ok(())
    }

    /// Destroys every object. Safe to call on partly created or null objects.
    ///
    /// # Safety
    ///
    /// `gpu` must be the one the objects were created on, and it must be done using them.
    unsafe fn destroy(&mut self, gpu: &Gpu) {
        let device = &gpu.device;
        // SAFETY: By the type invariants each handle is null, which these commands accept, or a
        // live object of the caller's device, which is idle. Destroying a pool frees its
        // command buffer.
        unsafe {
            device.destroy_fence(self.done, None);
            device.destroy_command_pool(self.encode_pool, None);
            device.destroy_command_pool(self.upload_pool, None);
            device.destroy_query_pool(self.feedback, None);
            self.bitstream.destroy(gpu);
            self.staging.destroy(gpu);
            self.reference.destroy(gpu);
            self.source.destroy(gpu);
            self.session.destroy(gpu);
        }
        *self = Self::null();
    }
}

/// Creates a command pool for `family` and one command buffer in it that is recorded anew for
/// each picture.
///
/// # Safety
///
/// `device` must be live and have a queue of `family`.
unsafe fn commands(
    device: &ash::Device,
    family: u32,
) -> Result<(vk::CommandPool, vk::CommandBuffer), Error> {
    let pool = vk::CommandPoolCreateInfo::default()
        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
        .queue_family_index(family);
    // SAFETY: The caller guarantees the device and the family.
    let pool = unsafe { device.create_command_pool(&pool, None) }
        .map_err(Error::vulkan("vkCreateCommandPool"))?;

    let mut buffer = vk::CommandBuffer::null();
    let info = vk::CommandBufferAllocateInfo::default()
        .command_pool(pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    // SAFETY: The pool was created above, and `buffer` has room for the one handle asked for.
    // The command is called through its pointer because the wrapper returns a `Vec`.
    let result = unsafe {
        (device.fp_v1_0().allocate_command_buffers)(
            device.handle(),
            &raw const info,
            &raw mut buffer,
        )
    };
    if let Err(result) = result.result() {
        // SAFETY: The pool was created above and nothing uses it.
        unsafe { device.destroy_command_pool(pool, None) };
        return Err(Error::Vulkan {
            command: "vkAllocateCommandBuffers",
            result,
        });
    }
    Ok((pool, buffer))
}

/// An encoded picture.
pub(crate) struct EncodedFrame<'a> {
    /// The picture as an H.264 annex B byte stream: its slices, without parameter sets.
    pub(crate) bitstream: &'a [u8],
    /// Whether a decoder can start at the picture.
    pub(crate) is_idr: bool,
    /// How long the GPU took: from handing it the encode to having the picture's bytes.
    pub(crate) encode_time: Duration,
}

/// An H.264 encoder on the GPU.
///
/// # Invariants
///
/// - `objects` is filled on `gpu`, from the moment the value exists until it is dropped.
/// - Nothing the encoder submitted is running on the GPU between two calls of its methods.
/// - `frame` pictures have been encoded, each into the slot [`Encoder::slot`] gives for it.
/// - `position` is where the next picture stands in the stream those pictures form.
pub(crate) struct Encoder {
    objects: Objects,
    tuning: vk::VideoEncodeTuningModeKHR,
    /// The number of the next picture. At 60 pictures a second, 64 bits last ten thousand
    /// million years, where 32 would run out in the third year of a recorder left running.
    frame: u64,
    /// Where the next picture stands among the groups of pictures. What H.264 stores of a
    /// picture's place in the stream is derived from it where the picture is described.
    position: Position,
    // Dropped last, after `Drop` destroyed `objects`.
    gpu: Gpu,
}

impl Encoder {
    /// Sets up an encoder for the stream [`stream`] describes, on the GPU best suited to it.
    ///
    /// The error says in one line what the machine lacks if it cannot.
    pub(crate) fn new() -> Result<Self, Error> {
        let gpu = Gpu::open()?;
        let (tuning, capabilities) = profile::choose(&gpu)?;

        let mut objects = Objects::null();
        let filled = profile::with_profile(tuning, |profile| {
            // SAFETY: The objects are null, `with_profile` made the profile, and `choose` got
            // the capabilities from the driver of `gpu` for the profile of the same tuning
            // mode.
            unsafe { objects.fill(&gpu, profile, &capabilities) }
        });
        if let Err(error) = filled {
            // SAFETY: The objects were created on `gpu`, and nothing was submitted that could
            // use them.
            unsafe { objects.destroy(&gpu) };
            return Err(error);
        }

        // INVARIANT: The objects were filled on `gpu` just now, nothing was submitted, and no
        // picture was encoded, so the next one starts the stream.
        Ok(Self {
            objects,
            tuning,
            frame: 0,
            position: Position::START,
            gpu,
        })
    }

    /// Returns the name the driver gives the GPU.
    pub(crate) fn gpu_name(&self) -> &str {
        &self.gpu.name
    }

    /// Returns the tuning mode the driver accepted, in words.
    pub(crate) fn tuning_name(&self) -> &'static str {
        if self.tuning == vk::VideoEncodeTuningModeKHR::ULTRA_LOW_LATENCY {
            "ultra low latency"
        } else {
            "low latency"
        }
    }

    /// Returns the sequence and the picture parameter set of the stream as an annex B byte
    /// stream, as the driver encodes them.
    pub(crate) fn parameter_sets(&self) -> &[u8] {
        &self.objects.session.parameter_sets
    }

    /// Returns the pixels of the next picture, to draw it into: rows from the top, each pixel
    /// as blue, green, red and alpha.
    pub(crate) fn pixels(&mut self) -> &mut [u8] {
        let staging = &self.objects.staging;
        // SAFETY: By the invariant of `HostBuffer` the pointer is to `size` initialised bytes
        // that stay mapped while the encoder lives. By the invariant of `Encoder` the GPU does
        // not touch them now, and the mutable borrow keeps `encode` from submitting anything
        // while the slice is used.
        unsafe { slice::from_raw_parts_mut(staging.mapped.as_ptr(), staging.size) }
    }

    /// Makes the next picture an IDR picture, whatever its turn would have been.
    ///
    /// A stream that lost a picture after it was encoded needs one: the pictures after the lost
    /// one are predicted from it, and a decoder that never got it cannot follow them.
    #[expect(dead_code, reason = "for the recorder, which a later commit adds")]
    pub(crate) fn request_keyframe(&mut self) {
        // INVARIANT: An IDR picture may stand anywhere in a stream.
        self.position = self.position.at_keyframe();
    }

    /// Encodes the picture in [`Encoder::pixels`] as the next picture of the stream.
    ///
    /// Allocates nothing: every structure is on the stack, and the command buffers, the fence
    /// and the query are the ones made at start-up.
    pub(crate) fn encode(&mut self) -> Result<EncodedFrame<'_>, Error> {
        // SAFETY: By the type invariants the objects are live and the GPU is idle.
        unsafe { self.upload() }?;
        // SAFETY: As above: `upload` waited for its commands.
        unsafe { self.record_encode() }?;

        let started = Instant::now();
        // SAFETY: The commands were recorded just now, for the queue they are submitted to.
        unsafe { self.submit(self.gpu.encode_queue, self.objects.encode_commands) }?;
        let mut feedback = [Feedback::default()];
        // SAFETY: The pool is live, its one query was ended by the commands that just ran, and
        // `Feedback` has the layout of the result with the status.
        unsafe {
            self.gpu.device.get_query_pool_results(
                self.objects.feedback,
                FEEDBACK_QUERY,
                &mut feedback,
                vk::QueryResultFlags::WITH_STATUS_KHR,
            )
        }
        .map_err(Error::vulkan("vkGetQueryPoolResults"))?;
        let encode_time = started.elapsed();

        let [feedback] = feedback;
        let bitstream = &self.objects.bitstream;
        let start = feedback.offset as usize;
        let end = start.saturating_add(feedback.bytes_written as usize);
        if feedback.status != vk::QueryResultStatusKHR::COMPLETE.as_raw() || end > bitstream.size {
            return Err(Error::Unsupported(format!(
                "{} did not encode picture {} (query status {})",
                self.gpu.name, self.frame, feedback.status
            )));
        }
        let is_idr = self.position.is_idr();
        // INVARIANT: The picture is encoded, into the slot `slot` gives for it, and the next
        // one follows it in the stream.
        self.frame += 1;
        self.position = self.position.after_picture();

        // SAFETY: By the invariant of `HostBuffer` the pointer is to `size` initialised bytes
        // that stay mapped while the encoder lives, and the range was checked to lie within
        // them. The GPU is done writing them, and the borrow of the encoder keeps it from
        // being asked to write them again while the slice is used.
        let bitstream =
            unsafe { slice::from_raw_parts(bitstream.mapped.as_ptr().add(start), end - start) };
        Ok(EncodedFrame {
            bitstream,
            is_idr,
            encode_time,
        })
    }

    /// Returns the slot that holds the decoded form of picture `frame`: the slots take turns,
    /// so that a picture is written to the slot its predecessor does not occupy.
    const fn slot(frame: u64) -> u8 {
        (frame % DPB_SLOTS as u64) as u8
    }

    /// Copies the picture from the staging buffer to the source image, and waits for it.
    ///
    /// # Safety
    ///
    /// The objects must be live and the GPU idle.
    unsafe fn upload(&self) -> Result<(), Error> {
        let device = &self.gpu.device;
        let objects = &self.objects;
        let commands = objects.upload_commands;

        // The whole image is overwritten, so what it held is thrown away, whichever layout the
        // last encode left it in.
        let barriers = [vk::ImageMemoryBarrier2::default()
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(objects.source.image)
            .subresource_range(color_layers(1))];
        let dependency = vk::DependencyInfo::default().image_memory_barriers(&barriers);
        let regions = [vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .image_extent(vk::Extent3D {
                width: stream::WIDTH,
                height: stream::HEIGHT,
                depth: 1,
            })];
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);

        // SAFETY: The caller guarantees live objects and an idle GPU, so the command buffer is
        // not in use, and beginning it resets it. The staging buffer holds a whole picture in
        // the format of the image, which is in the layout the barrier gave it when it is copied
        // to.
        unsafe {
            device
                .begin_command_buffer(commands, &begin)
                .map_err(Error::vulkan("vkBeginCommandBuffer"))?;
            device.cmd_pipeline_barrier2(commands, &dependency);
            device.cmd_copy_buffer_to_image(
                commands,
                objects.staging.buffer,
                objects.source.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &regions,
            );
            device
                .end_command_buffer(commands)
                .map_err(Error::vulkan("vkEndCommandBuffer"))?;
            self.submit(self.gpu.upload_queue, commands)
        }
    }

    /// Records the commands that encode the source image as the next picture.
    ///
    /// # Safety
    ///
    /// The objects must be live and the GPU idle, with the picture in the source image.
    unsafe fn record_encode(&self) -> Result<(), Error> {
        let device = &self.gpu.device;
        let video = self.gpu.video.fp();
        let objects = &self.objects;
        let commands = objects.encode_commands;
        let extent = vk::Extent2D {
            width: stream::WIDTH,
            height: stream::HEIGHT,
        };

        let is_first = self.frame == 0;
        let since_idr = self.position.since_idr;
        let is_idr = self.position.is_idr();
        let setup_slot = Self::slot(self.frame);
        // The first picture has none before it, and is not predicted: for it the slot named
        // here is not used.
        let reference_slot = Self::slot(self.frame.saturating_sub(1));

        // The decoded form of this picture, which the next one is predicted from, and that of
        // the picture before, which this one is predicted from unless a decoder may start here.
        let slot_resource = |slot: u8| {
            vk::VideoPictureResourceInfoKHR::default()
                .coded_extent(extent)
                .base_array_layer(u32::from(slot))
                .image_view_binding(objects.reference.view)
        };
        let setup_resource = slot_resource(setup_slot);
        let reference_resource = slot_resource(reference_slot);
        let setup_std = reference_info(since_idr);
        let reference_std = reference_info(since_idr.saturating_sub(1));
        let mut setup_h264 =
            vk::VideoEncodeH264DpbSlotInfoKHR::default().std_reference_info(&setup_std);
        let mut reference_h264 =
            vk::VideoEncodeH264DpbSlotInfoKHR::default().std_reference_info(&reference_std);
        let setup = vk::VideoReferenceSlotInfoKHR::default()
            .slot_index(i32::from(setup_slot))
            .picture_resource(&setup_resource)
            .push_next(&mut setup_h264);
        let references = [vk::VideoReferenceSlotInfoKHR::default()
            .slot_index(i32::from(reference_slot))
            .picture_resource(&reference_resource)
            .push_next(&mut reference_h264)];
        let bound = [
            vk::VideoReferenceSlotInfoKHR::default()
                .slot_index(NO_SLOT)
                .picture_resource(&setup_resource),
            references[0],
        ];
        let reference_count = usize::from(!is_idr);
        let references = &references[..reference_count];
        let bound = &bound[..=reference_count];

        // The rate control. The driver is told of it once, with the first picture, and has to
        // be shown the same again each time coding begins.
        let layers = [vk::VideoEncodeRateControlLayerInfoKHR::default()
            .average_bitrate(stream::AVERAGE_BITRATE)
            .max_bitrate(stream::MAX_BITRATE)
            .frame_rate_numerator(stream::FRAMES_PER_SECOND)
            .frame_rate_denominator(1)];
        let mut h264_rate_control = vk::VideoEncodeH264RateControlInfoKHR::default()
            .flags(
                vk::VideoEncodeH264RateControlFlagsKHR::REGULAR_GOP
                    | vk::VideoEncodeH264RateControlFlagsKHR::REFERENCE_PATTERN_FLAT,
            )
            .gop_frame_count(stream::IDR_PERIOD)
            .idr_period(stream::IDR_PERIOD)
            .consecutive_b_frame_count(0)
            .temporal_layer_count(layers.len() as u32);
        let mut rate_control = vk::VideoEncodeRateControlInfoKHR::default()
            .rate_control_mode(vk::VideoEncodeRateControlModeFlagsKHR::VBR)
            .layers(&layers)
            .virtual_buffer_size_in_ms(stream::RATE_CONTROL_WINDOW_MS)
            .initial_virtual_buffer_size_in_ms(stream::RATE_CONTROL_INITIAL_FILL_MS);
        let mut quality =
            vk::VideoEncodeQualityLevelInfoKHR::default().quality_level(session::QUALITY_LEVEL);

        // Mesa looks for the H.264 structure behind the general one, which is the order two
        // calls of `push_next` give when the H.264 structure goes first.
        let mut begin = vk::VideoBeginCodingInfoKHR::default()
            .video_session(objects.session.session)
            .video_session_parameters(objects.session.parameters)
            .reference_slots(bound);
        let mut control = vk::VideoCodingControlInfoKHR::default();
        if is_first {
            // A new session has to be reset before its first picture, and its rate control and
            // quality level are those of no stream until they are set.
            control = control
                .flags(
                    vk::VideoCodingControlFlagsKHR::RESET
                        | vk::VideoCodingControlFlagsKHR::ENCODE_RATE_CONTROL
                        | vk::VideoCodingControlFlagsKHR::ENCODE_QUALITY_LEVEL,
                )
                .push_next(&mut quality)
                .push_next(&mut h264_rate_control)
                .push_next(&mut rate_control);
        } else {
            begin = begin
                .push_next(&mut h264_rate_control)
                .push_next(&mut rate_control);
        }

        // The picture: one slice, a reference for the next picture, predicted from the picture
        // before it unless it is an IDR picture.
        let mut list0 = [NO_REFERENCE_PICTURE; REFERENCE_LIST_LEN];
        if !is_idr {
            list0[0] = reference_slot;
        }
        let lists = StdVideoEncodeH264ReferenceListsInfo {
            flags: StdVideoEncodeH264ReferenceListsInfoFlags {
                _bitfield_align_1: [],
                _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
            },
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            RefPicList0: list0,
            RefPicList1: [NO_REFERENCE_PICTURE; REFERENCE_LIST_LEN],
            refList0ModOpCount: 0,
            refList1ModOpCount: 0,
            refPicMarkingOpCount: 0,
            reserved1: [0; 7],
            pRefList0ModOperations: ptr::null(),
            pRefList1ModOperations: ptr::null(),
            pRefPicMarkingOperations: ptr::null(),
        };
        let mut picture_flags = StdVideoEncodeH264PictureInfoFlags {
            _bitfield_align_1: [],
            _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
        };
        picture_flags.set_IdrPicFlag(u32::from(is_idr));
        picture_flags.set_is_reference(1);
        let picture = StdVideoEncodeH264PictureInfo {
            flags: picture_flags,
            seq_parameter_set_id: session::PARAMETER_SET_ID,
            pic_parameter_set_id: session::PARAMETER_SET_ID,
            idr_pic_id: self.position.idr_pic_id(),
            primary_pic_type: picture_type(since_idr),
            frame_num: since_idr,
            PicOrderCnt: order_count(since_idr),
            temporal_id: 0,
            reserved1: [0; 3],
            // Mesa reads the lists of every picture that is not an IDR picture.
            pRefLists: &raw const lists,
        };
        let slice_header = StdVideoEncodeH264SliceHeader {
            flags: StdVideoEncodeH264SliceHeaderFlags {
                _bitfield_align_1: [],
                _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
            },
            first_mb_in_slice: 0,
            slice_type: if is_idr {
                StdVideoH264SliceType_STD_VIDEO_H264_SLICE_TYPE_I
            } else {
                StdVideoH264SliceType_STD_VIDEO_H264_SLICE_TYPE_P
            },
            slice_alpha_c0_offset_div2: 0,
            slice_beta_offset_div2: 0,
            slice_qp_delta: 0,
            reserved1: 0,
            cabac_init_idc: StdVideoH264CabacInitIdc_STD_VIDEO_H264_CABAC_INIT_IDC_0,
            // The name is the standard's: the value 0 of `disable_deblocking_filter_idc` leaves
            // the filter on.
            disable_deblocking_filter_idc:
                StdVideoH264DisableDeblockingFilterIdc_STD_VIDEO_H264_DISABLE_DEBLOCKING_FILTER_IDC_DISABLED,
            pWeightTable: ptr::null(),
        };
        let slices =
            [vk::VideoEncodeH264NaluSliceInfoKHR::default().std_slice_header(&slice_header)];
        let mut h264_picture = vk::VideoEncodeH264PictureInfoKHR::default()
            .nalu_slice_entries(&slices)
            .std_picture_info(&picture);
        let encode = vk::VideoEncodeInfoKHR::default()
            .dst_buffer(objects.bitstream.buffer)
            .dst_buffer_offset(0)
            .dst_buffer_range(objects.bitstream.size as vk::DeviceSize)
            .src_picture_resource(
                vk::VideoPictureResourceInfoKHR::default()
                    .coded_extent(extent)
                    .image_view_binding(objects.source.view),
            )
            .setup_reference_slot(&setup)
            .reference_slots(references)
            .push_next(&mut h264_picture);

        // The upload left the source image as a copy destination. The reference image has no
        // layout before its first picture, and keeps the one it gets here.
        let barriers = [
            vk::ImageMemoryBarrier2::default()
                .dst_stage_mask(vk::PipelineStageFlags2::VIDEO_ENCODE_KHR)
                .dst_access_mask(vk::AccessFlags2::VIDEO_ENCODE_READ_KHR)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::VIDEO_ENCODE_SRC_KHR)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(objects.source.image)
                .subresource_range(color_layers(1)),
            vk::ImageMemoryBarrier2::default()
                .dst_stage_mask(vk::PipelineStageFlags2::VIDEO_ENCODE_KHR)
                .dst_access_mask(
                    vk::AccessFlags2::VIDEO_ENCODE_READ_KHR
                        | vk::AccessFlags2::VIDEO_ENCODE_WRITE_KHR,
                )
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::VIDEO_ENCODE_DPB_KHR)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(objects.reference.image)
                .subresource_range(color_layers(DPB_SLOTS)),
        ];
        let dependency = vk::DependencyInfo::default()
            .image_memory_barriers(&barriers[..=usize::from(is_first)]);
        let begin_commands = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        let end = vk::VideoEndCodingInfoKHR::default();

        // SAFETY: The caller guarantees live objects and an idle GPU, so the command buffer is
        // not in use, and beginning it resets it. Every structure above is fully initialised
        // and outlives the commands it is passed to. The pictures named are in the layouts the
        // barriers and earlier calls gave them: the slot referred to holds the picture before
        // this one by the invariant of `Encoder`, and no slot is referred to after the reset.
        // The query is reset before it is begun, inside the scope the video commands need.
        unsafe {
            device
                .begin_command_buffer(commands, &begin_commands)
                .map_err(Error::vulkan("vkBeginCommandBuffer"))?;
            device.cmd_pipeline_barrier2(commands, &dependency);
            device.cmd_reset_query_pool(commands, objects.feedback, FEEDBACK_QUERY, 1);
            (video.cmd_begin_video_coding_khr)(commands, &raw const begin);
            if is_first {
                (video.cmd_control_video_coding_khr)(commands, &raw const control);
            }
            device.cmd_begin_query(
                commands,
                objects.feedback,
                FEEDBACK_QUERY,
                vk::QueryControlFlags::empty(),
            );
            (self.gpu.video_encode.fp().cmd_encode_video_khr)(commands, &raw const encode);
            device.cmd_end_query(commands, objects.feedback, FEEDBACK_QUERY);
            (video.cmd_end_video_coding_khr)(commands, &raw const end);
            device
                .end_command_buffer(commands)
                .map_err(Error::vulkan("vkEndCommandBuffer"))
        }
    }

    /// Submits `commands` to `queue` and waits until they have run.
    ///
    /// # Safety
    ///
    /// `commands` must be recorded for `queue`, and nothing else may be running on the GPU.
    unsafe fn submit(&self, queue: vk::Queue, commands: vk::CommandBuffer) -> Result<(), Error> {
        let device = &self.gpu.device;
        let buffers = [commands];
        let submits = [vk::SubmitInfo::default().command_buffers(&buffers)];
        let fences = [self.objects.done];
        // SAFETY: The caller guarantees the commands and the queue. The fence is unsignalled:
        // it is created so and reset after each wait.
        unsafe {
            device
                .queue_submit(queue, &submits, self.objects.done)
                .map_err(Error::vulkan("vkQueueSubmit"))?;
            let waited = device.wait_for_fences(&fences, true, GPU_TIMEOUT_NS);
            if waited.is_err() {
                // INVARIANT: Nothing may be left running. A GPU that is only slow is waited
                // for without a limit, and one that is lost runs nothing, so the result does
                // not matter.
                let _ = device.device_wait_idle();
            }
            let reset = device.reset_fences(&fences);
            waited.map_err(Error::vulkan("vkWaitForFences"))?;
            reset.map_err(Error::vulkan("vkResetFences"))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: By the type invariants the objects are the device's own and nothing is
        // running that uses them.
        unsafe { self.objects.destroy(&self.gpu) };
    }
}

/// Where a picture stands among the groups of pictures of the stream.
///
/// A group is an IDR picture, at which a decoder can start, and the pictures that follow it up
/// to the next one. A group lasts [`stream::IDR_PERIOD`] pictures unless a keyframe is asked
/// for earlier.
///
/// # Invariants
///
/// `since_idr` is below [`stream::IDR_PERIOD`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Position {
    /// How many pictures lie between the picture and the IDR picture it follows, the IDR
    /// picture included: 0 for an IDR picture. It is the picture's `frame_num` (H.264 clause
    /// 7.4.3), because every picture is a reference.
    since_idr: u32,
    /// How many IDR pictures the stream holds before the picture.
    idr_pictures: u64,
}

impl Position {
    /// The first picture of a stream.
    const START: Self = Self {
        since_idr: 0,
        idr_pictures: 0,
    };

    /// Returns whether the picture is an IDR picture.
    const fn is_idr(self) -> bool {
        self.since_idr == 0
    }

    /// Returns the `idr_pic_id` of the picture, if it is an IDR picture.
    ///
    /// The identifier tells two IDR pictures in a row apart (H.264 clause 7.4.3). Counting the
    /// IDR pictures and starting over when the values run out gives neighbours different ones.
    const fn idr_pic_id(self) -> u16 {
        (self.idr_pictures % IDR_PIC_IDS) as u16
    }

    /// Returns where the picture after this one stands.
    const fn after_picture(self) -> Self {
        // INVARIANT: The remainder is below the period.
        Self {
            since_idr: (self.since_idr + 1) % stream::IDR_PERIOD,
            idr_pictures: self.idr_pictures + self.is_idr() as u64,
        }
    }

    /// Returns the position of an IDR picture that takes the place of this picture.
    const fn at_keyframe(self) -> Self {
        // INVARIANT: 0 is below the period.
        Self {
            since_idr: 0,
            ..self
        }
    }
}

/// Returns the type of the picture that comes `since_idr` pictures after an IDR picture.
const fn picture_type(since_idr: u32) -> StdVideoH264PictureType {
    if since_idr == 0 {
        StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_IDR
    } else {
        StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_P
    }
}

/// Returns the picture order count of the picture that comes `since_idr` pictures after an IDR
/// picture.
const fn order_count(since_idr: u32) -> i32 {
    (ORDER_COUNTS_PER_FRAME * since_idr) as i32
}

/// Returns what a decoder knows of the decoded picture that comes `since_idr` pictures after an
/// IDR picture. Every picture is a reference, so `frame_num` counts them (H.264 clause
/// 7.4.3).
const fn reference_info(since_idr: u32) -> StdVideoEncodeH264ReferenceInfo {
    StdVideoEncodeH264ReferenceInfo {
        flags: StdVideoEncodeH264ReferenceInfoFlags {
            _bitfield_align_1: [],
            _bitfield_1: __BindgenBitfieldUnit::new([0; 4]),
        },
        primary_pic_type: picture_type(since_idr),
        FrameNum: since_idr,
        PicOrderCnt: order_count(since_idr),
        long_term_pic_num: 0,
        long_term_frame_idx: 0,
        temporal_id: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns where the picture `pictures` after `position` stands.
    fn advanced(mut position: Position, pictures: u64) -> Position {
        for _ in 0..pictures {
            position = position.after_picture();
        }
        position
    }

    #[test]
    fn given_a_full_group_when_the_next_picture_comes_then_it_is_an_idr_picture() {
        let last_of_group = advanced(Position::START, u64::from(stream::IDR_PERIOD) - 1);

        assert!(!last_of_group.is_idr());
        assert_eq!(last_of_group.since_idr, stream::IDR_PERIOD - 1);
        let next = last_of_group.after_picture();
        assert!(next.is_idr());
        assert_eq!(next.idr_pic_id(), 1);
    }

    #[test]
    fn given_a_keyframe_asked_for_mid_group_when_it_comes_then_a_whole_group_follows_it() {
        let mid_group = advanced(Position::START, 10);

        let keyframe = mid_group.at_keyframe();

        assert!(keyframe.is_idr());
        assert_eq!(keyframe.idr_pic_id(), 1);
        let last_of_group = advanced(keyframe, u64::from(stream::IDR_PERIOD) - 1);
        assert!(!last_of_group.is_idr());
        assert!(last_of_group.after_picture().is_idr());
    }

    #[test]
    fn given_two_keyframes_in_a_row_when_numbered_then_their_identifiers_differ() {
        let first = Position::START;

        let second = first.after_picture().at_keyframe();

        assert!(first.is_idr() && second.is_idr());
        assert_ne!(first.idr_pic_id(), second.idr_pic_id());
    }

    #[test]
    fn given_more_idr_pictures_than_identifiers_when_one_is_numbered_then_the_numbers_start_over() {
        let numbered = |idr_pictures| {
            Position {
                since_idr: 0,
                idr_pictures,
            }
            .idr_pic_id()
        };

        assert_eq!(numbered(IDR_PIC_IDS - 1), u16::MAX);
        assert_eq!(numbered(IDR_PIC_IDS), 0);
    }

    #[test]
    fn given_more_pictures_than_32_bits_count_when_the_next_is_stored_then_the_slots_still_alternate()
     {
        let beyond_32_bits = u64::from(u32::MAX);

        assert_ne!(
            Encoder::slot(beyond_32_bits),
            Encoder::slot(beyond_32_bits + 1)
        );
    }
}
