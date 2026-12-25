// SPDX-License-Identifier: MIT

//! Loading Vulkan, choosing the GPU and creating the device the encoder runs on.

use core::{
    ffi::{
        CStr,
        c_char,
        c_int,
        c_void, //
    },
    mem, //
};

use ash::{
    khr,
    vk, //
};

use super::{
    Error,
    valve, //
};

// The two functions of the C library that load a shared library. They are declared by hand so
// that the command depends on no crate for them. Both have been part of every C library on Linux
// for as long as Rust has run there, and the declarations assume only the C calling convention
// with the argument types of `dlfcn.h`: an `int` is a `c_int`, and the rest are pointers.
unsafe extern "C" {
    /// `dlopen(3)`: loads the shared library `path` and returns a handle to it, or null.
    fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
    /// `dlsym(3)`: returns the address of `symbol` in the library of `handle`, or null.
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// `RTLD_NOW` of `dlfcn.h`: resolve every symbol at once. It has this value in glibc and musl.
const RTLD_NOW: c_int = 2;

/// The Vulkan loader, by the name its package installs for programs to open.
const VULKAN_LIBRARY: &CStr = c"libvulkan.so.1";
/// The loader's entry point, from which every other command is reached.
const GET_INSTANCE_PROC_ADDR: &CStr = c"vkGetInstanceProcAddr";

/// The Vulkan version the encoder is written against: the first with `synchronization2` in its
/// core, which the video extensions build on.
const API_VERSION: u32 = vk::API_VERSION_1_3;

/// The device extensions the encoder uses.
const DEVICE_EXTENSIONS: [&CStr; 4] = [
    khr::video_queue::NAME,
    khr::video_encode_queue::NAME,
    khr::video_encode_h264::NAME,
    valve::NAME,
];

/// Priority of each queue. Every queue is the only one of its family, so the value decides
/// nothing.
const QUEUE_PRIORITY: f32 = 1.0;

/// A physical device that has everything the encoder needs.
struct Candidate {
    physical_device: vk::PhysicalDevice,
    name: String,
    is_discrete: bool,
    upload_family: u32,
    encode_family: u32,
}

/// The GPU: a Vulkan instance and a device with a queue for uploads and one for encoding.
///
/// # Invariants
///
/// - `instance` and `device` are live until the value is dropped, and `physical_device` is the
///   device of `instance` that `device` was created on.
/// - `device` has Vulkan 1.3 with `synchronization2`, and [`DEVICE_EXTENSIONS`] with RGB
///   conversion enabled.
/// - `upload_queue` is a queue of `upload_family`, which has graphics, and `encode_queue` one of
///   `encode_family`, which encodes H.264. The two families differ.
pub(super) struct Gpu {
    instance: ash::Instance,
    pub(super) physical_device: vk::PhysicalDevice,
    pub(super) device: ash::Device,
    /// The commands of `VK_KHR_video_queue` that ask a physical device what it can do.
    pub(super) video_instance: khr::video_queue::Instance,
    /// The commands of `VK_KHR_video_queue` on the device.
    pub(super) video: khr::video_queue::Device,
    /// The commands of `VK_KHR_video_encode_queue` on the device.
    pub(super) video_encode: khr::video_encode_queue::Device,
    pub(super) upload_family: u32,
    pub(super) upload_queue: vk::Queue,
    pub(super) encode_family: u32,
    pub(super) encode_queue: vk::Queue,
    /// The memory types of the physical device.
    memory: vk::PhysicalDeviceMemoryProperties,
    /// The name the driver gives the GPU.
    pub(super) name: String,
}

impl Gpu {
    /// Opens the GPU that can encode, preferring a discrete one.
    ///
    /// The error names what each GPU lacks if none can.
    pub(super) fn open() -> Result<Self, Error> {
        let entry = load_vulkan()?;
        let application = vk::ApplicationInfo::default()
            .application_name(c"replaytrace")
            .api_version(API_VERSION);
        let info = vk::InstanceCreateInfo::default().application_info(&application);
        // SAFETY: `info` is fully initialised and points to data that outlives the call.
        let instance =
            unsafe { entry.create_instance(&info, None) }.map_err(|result| match result {
                // What the loader answers when it finds no driver at all.
                vk::Result::ERROR_INCOMPATIBLE_DRIVER => {
                    Error::Unsupported("no Vulkan driver is installed for this machine".into())
                }
                result => Error::Vulkan {
                    command: "vkCreateInstance",
                    result,
                },
            })?;

        // SAFETY: `instance` was created above from `entry` and is live.
        unsafe { Self::on_instance(&entry, &instance) }.inspect_err(|_| {
            // SAFETY: Whatever `on_instance` created on the instance it destroyed before it
            // failed, and nothing else uses the instance.
            unsafe { instance.destroy_instance(None) };
        })
    }

    /// Chooses a physical device of `instance` and creates the device on it.
    ///
    /// On failure nothing it created is left.
    ///
    /// # Safety
    ///
    /// `instance` must be a live instance of `entry`. On success the returned value owns it.
    unsafe fn on_instance(entry: &ash::Entry, instance: &ash::Instance) -> Result<Self, Error> {
        // SAFETY: The caller guarantees a live instance.
        let physical_devices = unsafe { instance.enumerate_physical_devices() }
            .map_err(Error::vulkan("vkEnumeratePhysicalDevices"))?;

        let mut candidates = Vec::new();
        let mut shortcomings = Vec::new();
        for physical_device in physical_devices {
            // SAFETY: `physical_device` was just enumerated from the live instance.
            match unsafe { examine(instance, physical_device) } {
                Ok(candidate) => candidates.push(candidate),
                Err(shortcoming) => shortcomings.push(shortcoming),
            }
        }
        // A machine with an integrated GPU often shows the game on the discrete one, and that
        // is where the frames to encode will be.
        candidates.sort_by_key(|candidate| !candidate.is_discrete);
        let Some(chosen) = candidates.into_iter().next() else {
            return Err(Error::Unsupported(if shortcomings.is_empty() {
                "no Vulkan device found".into()
            } else {
                format!("no GPU can record: {}", shortcomings.join("; "))
            }));
        };

        let queues = [chosen.upload_family, chosen.encode_family].map(|family| {
            vk::DeviceQueueCreateInfo::default()
                .queue_family_index(family)
                .queue_priorities(&[QUEUE_PRIORITY])
        });
        let extensions = DEVICE_EXTENSIONS.map(CStr::as_ptr);
        let mut vulkan13 = vk::PhysicalDeviceVulkan13Features::default().synchronization2(true);
        let mut rgb_conversion = valve::PhysicalDeviceVideoEncodeRgbConversionFeaturesVALVE {
            video_encode_rgb_conversion: vk::TRUE,
            ..Default::default()
        };
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&extensions)
            .push_next(&mut vulkan13)
            .push_next(&mut rgb_conversion);
        // SAFETY: `examine` found the two queue families, which differ, the extensions and the
        // features on this physical device, and `info` points to data that outlives the call.
        let device = unsafe { instance.create_device(chosen.physical_device, &info, None) }
            .map_err(Error::vulkan("vkCreateDevice"))?;

        // SAFETY: The device is live and was created with one queue in each of the families.
        let (upload_queue, encode_queue, memory) = unsafe {
            (
                device.get_device_queue(chosen.upload_family, 0),
                device.get_device_queue(chosen.encode_family, 0),
                instance.get_physical_device_memory_properties(chosen.physical_device),
            )
        };

        // INVARIANT: The instance and the device are live and handed over to the value. The
        // device was created on `physical_device` with the version, features, extensions and
        // queues the invariants name.
        Ok(Self {
            video_instance: khr::video_queue::Instance::new(entry, instance),
            video: khr::video_queue::Device::new(instance, &device),
            video_encode: khr::video_encode_queue::Device::new(instance, &device),
            instance: instance.clone(),
            physical_device: chosen.physical_device,
            device,
            upload_family: chosen.upload_family,
            upload_queue,
            encode_family: chosen.encode_family,
            encode_queue,
            memory,
            name: chosen.name,
        })
    }

    /// Allocates memory that satisfies `requirements`, of the first kind in `preferences` the
    /// GPU has. Each preference is a set of properties the memory must have.
    ///
    /// # Safety
    ///
    /// `requirements` must come from this device.
    pub(super) unsafe fn allocate(
        &self,
        requirements: vk::MemoryRequirements,
        preferences: &[vk::MemoryPropertyFlags],
    ) -> Result<vk::DeviceMemory, Error> {
        let types = || {
            self.memory
                .memory_types
                .iter()
                .zip(0..self.memory.memory_type_count)
        };
        let memory_type = preferences
            .iter()
            .find_map(|&properties| {
                types().find(|&(memory_type, index)| {
                    requirements.memory_type_bits & (1 << index) != 0
                        && memory_type.property_flags.contains(properties)
                })
            })
            .map(|(_, index)| index)
            .ok_or_else(|| {
                Error::Unsupported(format!("{} has no memory of a kind needed", self.name))
            })?;

        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type);
        // SAFETY: By the type invariant the device is live, and `info` is fully initialised.
        unsafe { self.device.allocate_memory(&info, None) }
            .map_err(Error::vulkan("vkAllocateMemory"))
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: By the type invariant both are live. Whoever created objects on the device
        // borrowed the value to do so and has destroyed them by now.
        unsafe {
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// Opens the Vulkan loader of the system.
fn load_vulkan() -> Result<ash::Entry, Error> {
    let missing = |what| Error::Unsupported(format!("{what}: is a Vulkan driver installed?"));

    // SAFETY: The name is a null-terminated string and the flag is one `dlopen` defines. The
    // loader is a library made to be opened this way.
    let library = unsafe { dlopen(VULKAN_LIBRARY.as_ptr(), RTLD_NOW) };
    if library.is_null() {
        return Err(missing("cannot open libvulkan.so.1"));
    }
    // SAFETY: `library` is the live handle `dlopen` returned, and the name is null-terminated.
    let symbol = unsafe { dlsym(library, GET_INSTANCE_PROC_ADDR.as_ptr()) };
    if symbol.is_null() {
        return Err(missing("libvulkan.so.1 is not a Vulkan loader"));
    }

    // SAFETY: The symbol is the loader's `vkGetInstanceProcAddr`, which has this signature. A
    // function pointer and a data pointer have the same representation on every platform with
    // `dlsym`, whose interface depends on it. The library is never closed, so the function
    // stays valid for as long as the process runs, which covers the entry point.
    Ok(unsafe {
        ash::Entry::from_static_fn(ash::StaticFn {
            get_instance_proc_addr: mem::transmute::<*mut c_void, vk::PFN_vkGetInstanceProcAddr>(
                symbol,
            ),
        })
    })
}

/// Looks at one physical device. The error says in a few words what it lacks.
///
/// # Safety
///
/// `physical_device` must be a physical device of the live `instance`.
unsafe fn examine(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
) -> Result<Candidate, String> {
    // SAFETY: The caller guarantees the physical device and its instance.
    let properties = unsafe { instance.get_physical_device_properties(physical_device) };
    let name = properties
        .device_name_as_c_str()
        .unwrap_or(c"a GPU without a name")
        .to_string_lossy()
        .into_owned();
    if properties.api_version < API_VERSION {
        return Err(format!("{name} has no Vulkan 1.3"));
    }

    // SAFETY: As above.
    let extensions = unsafe { instance.enumerate_device_extension_properties(physical_device) }
        .map_err(|result| format!("{name} does not list its extensions ({result:?})"))?;
    let missing = DEVICE_EXTENSIONS.into_iter().find(|&wanted| {
        !extensions
            .iter()
            .any(|extension| extension.extension_name_as_c_str() == Ok(wanted))
    });
    if let Some(missing) = missing {
        return Err(format!("{name} lacks {}", missing.to_string_lossy()));
    }

    let mut vulkan13 = vk::PhysicalDeviceVulkan13Features::default();
    let mut rgb_conversion = valve::PhysicalDeviceVideoEncodeRgbConversionFeaturesVALVE::default();
    let mut features = vk::PhysicalDeviceFeatures2::default()
        .push_next(&mut vulkan13)
        .push_next(&mut rgb_conversion);
    // SAFETY: As above. The device has Vulkan 1.3 and the extension, so it knows both
    // structures of the chain.
    unsafe { instance.get_physical_device_features2(physical_device, &mut features) };
    if vulkan13.synchronization2 == vk::FALSE
        || rgb_conversion.video_encode_rgb_conversion == vk::FALSE
    {
        return Err(format!("{name} cannot encode from RGB pictures"));
    }

    // SAFETY: As above.
    let family_count =
        unsafe { instance.get_physical_device_queue_family_properties2_len(physical_device) };
    let mut video = vec![vk::QueueFamilyVideoPropertiesKHR::default(); family_count];
    let mut families: Vec<vk::QueueFamilyProperties2<'_>> = video
        .iter_mut()
        .map(|video| vk::QueueFamilyProperties2::default().push_next(video))
        .collect();
    // SAFETY: As above, and `families` has room for every family.
    unsafe {
        instance.get_physical_device_queue_family_properties2(physical_device, &mut families);
    }
    let flags: Vec<vk::QueueFlags> = families
        .iter()
        .map(|family| family.queue_family_properties.queue_flags)
        .collect();

    let family = |suits: &dyn Fn(vk::QueueFlags, vk::VideoCodecOperationFlagsKHR) -> bool| {
        (0_u32..)
            .zip(flags.iter().zip(&video))
            .find(|&(_, (&flags, video))| suits(flags, video.video_codec_operations))
            .map(|(index, _)| index)
    };
    let encode_family = family(&|flags, codecs| {
        flags.contains(vk::QueueFlags::VIDEO_ENCODE_KHR)
            && codecs.contains(vk::VideoCodecOperationFlagsKHR::ENCODE_H264)
    })
    .ok_or_else(|| format!("{name} has no queue that encodes H.264"))?;
    // A queue with graphics also transfers, which is what an upload is, and it is the kind of
    // queue a game's frames will come from.
    let upload_family = family(&|flags, _| {
        flags.contains(vk::QueueFlags::GRAPHICS)
            && !flags.contains(vk::QueueFlags::VIDEO_ENCODE_KHR)
    })
    .ok_or_else(|| format!("{name} has no graphics queue apart from its encode queue"))?;

    Ok(Candidate {
        physical_device,
        name,
        is_discrete: properties.device_type == vk::PhysicalDeviceType::DISCRETE_GPU,
        upload_family,
        encode_family,
    })
}
