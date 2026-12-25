// SPDX-License-Identifier: MIT

//! How a picture of the test pattern carries its number.
//!
//! The top of the picture is two rows of [`BITS`] blocks. The upper row spells the frame number
//! in binary, most significant bit on the left, with a white block for a one and a black block
//! for a zero. The lower row is the complement of the upper one. A reader that finds a column
//! whose two blocks are alike knows that the picture is damaged and has no number.
//!
//! `examples/check_frames.rs` includes this file to read the numbers back from a decoded clip.

#![forbid(unsafe_code)]

use core::ops::Range;

/// Bits of the frame number a picture carries. The number wraps after 18 minutes at 60 Hz.
pub(super) const BITS: u32 = 16;
/// Height of a block of the code in pixels: five macroblocks, far more than an encoder smears.
pub(super) const BLOCK_HEIGHT: usize = 80;
/// Height of the code in pixels: the row of the number and the row of its complement.
pub(super) const HEIGHT: usize = 2 * BLOCK_HEIGHT;

/// Luma of black in narrow range video (Rec. ITU-R BT.709-6, item 4.6).
const LUMA_BLACK: u64 = 16;
/// Luma of white in narrow range video (Rec. ITU-R BT.709-6, item 4.6).
const LUMA_WHITE: u64 = 235;
/// A block brighter than this is white.
const LUMA_THRESHOLD: u64 = (LUMA_BLACK + LUMA_WHITE) / 2;

/// The part of a block's width, and of its height, left out on each side when the block is
/// read, as a divisor. An encoder blurs the edges of a block into its neighbours.
const MARGIN_DIVISOR: usize = 4;

/// Reads the frame number back from the luma of a decoded picture.
///
/// `luma` is the top [`HEIGHT`] rows of the picture, one byte per sample and `width` samples
/// per row. Returns `None` for a picture that does not carry a number: one that is damaged, or
/// too small.
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "the checker reads numbers back, the recorder only draws them"
    )
)]
pub(super) fn read(luma: &[u8], width: usize) -> Option<u32> {
    let block_width = width / BITS as usize;
    let mut number = 0;
    for column in 0..BITS as usize {
        let left = column * block_width;
        let is_one = is_white(luma, width, left..left + block_width, 0)?;
        let complement = is_white(luma, width, left..left + block_width, BLOCK_HEIGHT)?;
        if is_one == complement {
            return None;
        }
        number = number << 1 | u32::from(is_one);
    }
    Some(number)
}

/// Tells whether the block in `columns` whose first row is `top` is white.
#[cfg_attr(not(test), allow(dead_code, reason = "part of reading numbers back"))]
fn is_white(luma: &[u8], width: usize, columns: Range<usize>, top: usize) -> Option<bool> {
    let margin_x = columns.len() / MARGIN_DIVISOR;
    let margin_y = BLOCK_HEIGHT / MARGIN_DIVISOR;
    let (left, right) = (columns.start + margin_x, columns.end - margin_x);

    let mut sum = 0;
    let mut count = 0;
    for y in top + margin_y..top + BLOCK_HEIGHT - margin_y {
        let samples = luma.get(y * width + left..y * width + right)?;
        sum += samples.iter().map(|&sample| u64::from(sample)).sum::<u64>();
        count += samples.len() as u64;
    }
    (count != 0).then(|| sum / count > LUMA_THRESHOLD)
}
