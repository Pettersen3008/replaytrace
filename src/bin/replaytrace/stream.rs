// SPDX-License-Identifier: MIT

//! The video stream ReplayTrace produces.
//!
//! One stream is all the recorder makes, so its properties are constants and not settings. They
//! are gathered here because the encoder, the parameter sets and the file each state them.

#![forbid(unsafe_code)]

use core::time::Duration;

/// Nanoseconds in a second.
const NANOS_PER_SECOND: u64 = 1_000_000_000;
/// Milliseconds in a second.
const MILLIS_PER_SECOND: u64 = 1000;
/// Bits in a byte, for turning a bitrate into a size.
const BITS_PER_BYTE: u64 = 8;

/// Width of a picture in pixels: that of the monitor the first target machine plays on.
pub(crate) const WIDTH: u32 = 2560;
/// Height of a picture in pixels.
pub(crate) const HEIGHT: u32 = 1440;

/// Pictures per second.
pub(crate) const FRAMES_PER_SECOND: u32 = 60;
/// How long a picture is shown, to the nanosecond below.
pub(crate) const FRAME_TIME: Duration =
    Duration::from_nanos(NANOS_PER_SECOND / FRAMES_PER_SECOND as u64);

/// Every this many pictures, one is an IDR picture, which decodes without the ones before it.
///
/// One a second bounds how far a saved clip can start from the moment asked for, and how long a
/// player takes to seek.
pub(crate) const IDR_PERIOD: u32 = FRAMES_PER_SECOND;

/// The bitrate the rate control aims for over time, in bits per second.
pub(crate) const AVERAGE_BITRATE: u64 = 30_000_000;
/// The bitrate the rate control may reach while a scene is hard to encode, in bits per second.
///
/// It bounds the memory a stretch of video can take, which is what the recorder's fixed block of
/// memory is sized by.
pub(crate) const MAX_BITRATE: u64 = AVERAGE_BITRATE * 3 / 2;

/// `colour_primaries` 1 of Rec. ITU-T H.273, table 2: those of Rec. ITU-R BT.709.
pub(crate) const COLOR_PRIMARIES: u8 = 1;
/// `transfer_characteristics` 1 of Rec. ITU-T H.273, table 3: that of Rec. ITU-R BT.709.
pub(crate) const TRANSFER_CHARACTERISTICS: u8 = 1;
/// `matrix_coefficients` 1 of Rec. ITU-T H.273, table 4: those of Rec. ITU-R BT.709.
///
/// The VCN 5 firmware of the Radeon RX 9070 XT converts RGB correctly only with this matrix in
/// narrow range, so that is what the stream is.
pub(crate) const MATRIX_COEFFICIENTS: u8 = 1;
/// Whether luma spans all of 0 to 255. It does not: the range is the narrow one, 16 to 235.
pub(crate) const FULL_RANGE: bool = false;

/// The time over which the rate control evens out the bitrate, in milliseconds.
///
/// It is the length of the encoder's virtual buffer. One IDR period lets a keyframe, which is
/// several times the size of the pictures after it, be paid for by the second it starts.
pub(crate) const RATE_CONTROL_WINDOW_MS: u32 = 1000;

/// How full the rate control's virtual buffer is when the stream starts, in milliseconds.
///
/// Half is this project's choice, not a rule of H.264 or Vulkan. From the middle the rate
/// control has room both ways: the first keyframe may cost more than the average bitrate pays
/// for, and the pictures after it less.
pub(crate) const RATE_CONTROL_INITIAL_FILL_MS: u32 = RATE_CONTROL_WINDOW_MS / 2;

/// Returns the most bytes `seconds` of the stream take: over any stretch the rate control
/// spends at most the highest bitrate, plus once what its virtual buffer holds.
pub(crate) const fn max_bytes(seconds: u32) -> u64 {
    let millis = seconds as u64 * MILLIS_PER_SECOND + RATE_CONTROL_WINDOW_MS as u64;
    MAX_BITRATE * millis / MILLIS_PER_SECOND / BITS_PER_BYTE
}
