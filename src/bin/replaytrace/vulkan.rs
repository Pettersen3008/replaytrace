// SPDX-License-Identifier: MIT

//! The GPU: Vulkan, and the H.264 encoder of Vulkan Video.
//!
//! All of the command's `unsafe` code is in this module. What it offers the rest is safe: an
//! [`Encoder`] that takes pictures and returns an H.264 byte stream.
//!
//! # Structure
//!
//! - `device`: loading Vulkan, choosing the GPU and creating the device.
//! - `encoder`: the objects one picture passes through, and the work per picture.
//! - `profile`: the video profile, and what the driver can do with it.
//! - `session`: the video session and its parameter sets.
//! - `valve`: `VK_VALVE_video_encode_rgb_conversion`, which `ash` does not know yet.

#![allow(unsafe_code, reason = "Vulkan is a C interface")]

mod device;
mod encoder;
mod profile;
mod session;
mod valve;

use core::fmt;

use ash::vk;

pub(crate) use encoder::{
    BITSTREAM_BYTES,
    Encoder, //
};

/// Why the encoder could not be set up, or could not encode.
#[derive(Debug)]
pub(crate) enum Error {
    /// The machine lacks something the encoder needs. The text says what, in one line.
    Unsupported(String),
    /// A Vulkan command failed.
    Vulkan {
        /// The command.
        command: &'static str,
        /// What it returned.
        result: vk::Result,
    },
}

impl Error {
    /// Returns a function that turns the result of `command` into an error, for `map_err`.
    fn vulkan(command: &'static str) -> impl FnOnce(vk::Result) -> Self {
        move |result| Self::Vulkan { command, result }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(what) => formatter.write_str(what),
            Self::Vulkan { command, result } => write!(formatter, "{command} failed: {result:?}"),
        }
    }
}
