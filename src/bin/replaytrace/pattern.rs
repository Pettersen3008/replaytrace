// SPDX-License-Identifier: MIT

//! The test pattern `check-encode` feeds the encoder.
//!
//! Each picture carries its own number in a form a program can read back from the decoded
//! video, so a checker can prove that every picture came out once and in order. The rest of the
//! picture is there for people and for the encoder: a texture that scrolls, a bar that sweeps
//! across it and a band of noise that nothing can predict, which keeps the rate control busy.
//!
//! # Structure
//!
//! - `code`: how a picture carries its number, and reading it back.

#![forbid(unsafe_code)]

mod code;

/// Bytes of a pixel in `B8G8R8A8_UNORM`, the format of the encoder's input.
const BYTES_PER_PIXEL: usize = 4;
/// A white pixel, as blue, green, red and alpha.
const WHITE: [u8; BYTES_PER_PIXEL] = [255; BYTES_PER_PIXEL];
/// A black pixel, as blue, green, red and alpha.
const BLACK: [u8; BYTES_PER_PIXEL] = [0, 0, 0, 255];
/// The alpha of every pixel. The encoder does not read it.
const OPAQUE: u8 = 255;

/// Pixels the texture moves to the left from one picture to the next.
const SCROLL_SPEED: usize = 4;
/// Distance between the dark lines of the texture, which give the eye something to follow.
const GRID_SPACING: usize = 64;
/// Brightness of a grid line relative to the texture under it, as a right shift.
const GRID_DARKENING: u32 = 2;
/// How far apart the blue of the texture repeats along a row, in pixels. Like the period of
/// red it divides 2560, so the scrolling picture has no seam.
const BLUE_PERIOD: usize = 512;
/// How far apart the green of the texture repeats down a column, in pixels.
const GREEN_PERIOD: usize = 320;
/// How far apart the red of the texture repeats along a diagonal, in pixels.
const RED_PERIOD: usize = 640;
/// The brightest level of the texture. It stays below white, which is left to the bar and the
/// code.
const TEXTURE_PEAK: usize = 200;

/// Width of the moving bar in pixels.
const BAR_WIDTH: usize = 32;
/// Pixels the bar moves to the right from one picture to the next.
const BAR_SPEED: usize = 8;

/// Height of the band of noise at the bottom of the picture, in pixels: a third of a 1440p
/// picture. Measured on a Radeon RX 9070 XT, this much noise costs more than 30 Mbit/s at the
/// encoder's best quality, so the rate control has to hold the stream back. With a band of 96
/// rows it never did, and the stream stayed at 12 Mbit/s.
const NOISE_HEIGHT: usize = 480;
/// Side of a square of noise in pixels. Squares cost the encoder less than single pixels, which
/// leaves bits for the rest of the picture.
const NOISE_BLOCK: usize = 4;
/// The shifts of the 64-bit xorshift generator (G. Marsaglia, "Xorshift RNGs", 2003).
const XORSHIFT: [u32; 3] = [13, 7, 17];
/// 2^64 divided by the golden ratio, an odd number that spreads frame numbers over all 64 bits
/// to seed the generator (as in SplitMix64).
const SEED_SPREAD: u64 = 0x9E37_79B9_7F4A_7C15;

/// Draws the pictures of the test pattern.
pub(crate) struct Pattern {
    /// Width of a picture in pixels.
    width: usize,
    /// The texture behind everything else, as rows of pixels. Computed once, because every
    /// picture shows it, moved.
    texture: Vec<u8>,
}

impl Pattern {
    /// Prepares a pattern for pictures of `width` by `height` pixels.
    pub(crate) fn new(width: usize, height: usize) -> Self {
        let mut texture = Vec::with_capacity(width * height * BYTES_PER_PIXEL);
        for y in 0..height {
            for x in 0..width {
                let on_grid = x % GRID_SPACING == 0 || y % GRID_SPACING == 0;
                let shade = |level: u8| {
                    if on_grid {
                        level >> GRID_DARKENING
                    } else {
                        level
                    }
                };
                texture.extend_from_slice(&[
                    shade(triangle_wave(x, BLUE_PERIOD)),
                    shade(triangle_wave(y, GREEN_PERIOD)),
                    shade(triangle_wave(x + y, RED_PERIOD)),
                    OPAQUE,
                ]);
            }
        }
        Self { width, texture }
    }

    /// Draws picture number `frame` into `pixels`, which holds rows of `B8G8R8A8` pixels.
    ///
    /// Never allocates.
    pub(crate) fn draw(&self, frame: u32, pixels: &mut [u8]) {
        let row_bytes = self.width * BYTES_PER_PIXEL;
        if row_bytes == 0 {
            return;
        }

        self.draw_texture(frame, pixels, row_bytes);
        draw_noise(frame, pixels, row_bytes);
        self.draw_bar(frame, pixels, row_bytes);
        // Last, so that nothing covers the number.
        self.draw_code(frame, pixels, row_bytes);
    }

    /// Fills the picture with the texture, moved to the left by a distance that grows with
    /// `frame`. What leaves on the left comes back on the right.
    fn draw_texture(&self, frame: u32, pixels: &mut [u8], row_bytes: usize) {
        let shift = (frame as usize * SCROLL_SPEED % self.width) * BYTES_PER_PIXEL;
        let rows = pixels
            .chunks_exact_mut(row_bytes)
            .zip(self.texture.chunks_exact(row_bytes));
        for (row, texture) in rows {
            let (wrapped, visible) = texture.split_at(shift);
            let (left, right) = row.split_at_mut(visible.len());
            left.copy_from_slice(visible);
            right.copy_from_slice(wrapped);
        }
    }

    /// Draws a white bar from below the code to the bottom, further right with every `frame`.
    fn draw_bar(&self, frame: u32, pixels: &mut [u8], row_bytes: usize) {
        let left = frame as usize * BAR_SPEED;
        for row in pixels.chunks_exact_mut(row_bytes).skip(code::HEIGHT) {
            for column in left..left + BAR_WIDTH {
                let start = column % self.width * BYTES_PER_PIXEL;
                if let Some(pixel) = row.get_mut(start..start + BYTES_PER_PIXEL) {
                    pixel.copy_from_slice(&WHITE);
                }
            }
        }
    }

    /// Draws the number `frame` and its complement as two rows of blocks at the top, as
    /// [`code`] lays them out.
    fn draw_code(&self, frame: u32, pixels: &mut [u8], row_bytes: usize) {
        let block_bytes = self.width / code::BITS as usize * BYTES_PER_PIXEL;
        if block_bytes == 0 {
            return;
        }

        let rows = pixels.chunks_exact_mut(row_bytes).take(code::HEIGHT);
        for (y, row) in rows.enumerate() {
            let is_complement = y >= code::BLOCK_HEIGHT;
            let blocks = row.chunks_exact_mut(block_bytes).take(code::BITS as usize);
            for (bit, block) in (0..code::BITS).rev().zip(blocks) {
                let is_one = frame >> bit & 1 == 1;
                let color = if is_one != is_complement {
                    WHITE
                } else {
                    BLACK
                };
                block.as_chunks_mut().0.fill(color);
            }
        }
    }
}

/// Fills the bottom of the picture with grey squares that differ from one `frame` to the next.
fn draw_noise(frame: u32, pixels: &mut [u8], row_bytes: usize) {
    let band_bytes = (NOISE_HEIGHT * row_bytes).min(pixels.len());
    let band_start = pixels.len() - band_bytes;
    let Some(band) = pixels.get_mut(band_start..) else {
        return;
    };

    let [first, second, third] = XORSHIFT;
    let mut state = (u64::from(frame) + 1).wrapping_mul(SEED_SPREAD);
    for rows in band.chunks_mut(NOISE_BLOCK * row_bytes) {
        let (top, below) = rows.split_at_mut(row_bytes.min(rows.len()));
        for square in top.chunks_mut(NOISE_BLOCK * BYTES_PER_PIXEL) {
            state ^= state << first;
            state ^= state >> second;
            state ^= state << third;
            let [level, ..] = state.to_le_bytes();
            square.as_chunks_mut().0.fill([level, level, level, OPAQUE]);
        }
        for row in below.chunks_exact_mut(row_bytes) {
            row.copy_from_slice(top);
        }
    }
}

/// Returns a level that rises from 0 to [`TEXTURE_PEAK`] and falls back over `period` positions.
fn triangle_wave(position: usize, period: usize) -> u8 {
    let half = period / 2;
    let phase = position % period;
    let rising = if phase < half { phase } else { period - phase };
    (rising * TEXTURE_PEAK / half) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = 320;
    /// Tall enough that rows of plain texture lie between the code and the noise.
    const HEIGHT: usize = code::HEIGHT + NOISE_HEIGHT + 32;

    /// Returns what a decoder would give for the luma of the code of `pixels`: the green
    /// channel stands in for it, since the code is black and white.
    fn code_luma(pixels: &[u8]) -> Vec<u8> {
        pixels
            .as_chunks::<BYTES_PER_PIXEL>()
            .0
            .iter()
            .take(WIDTH * code::HEIGHT)
            .map(|&[_, green, ..]| green)
            .collect()
    }

    #[test]
    fn given_a_drawn_picture_when_its_number_is_read_back_then_it_is_the_frame_number() {
        let pattern = Pattern::new(WIDTH, HEIGHT);
        let mut pixels = vec![0; WIDTH * HEIGHT * BYTES_PER_PIXEL];

        for frame in [0, 1, 599, 7199, 0xA5A5, u32::from(u16::MAX)] {
            pattern.draw(frame, &mut pixels);

            assert_eq!(code::read(&code_luma(&pixels), WIDTH), Some(frame));
        }
    }

    #[test]
    fn given_a_picture_without_the_complement_row_when_read_then_it_has_no_number() {
        let all_white = vec![u8::MAX; WIDTH * code::HEIGHT];

        assert_eq!(code::read(&all_white, WIDTH), None);
    }

    #[test]
    fn given_two_pictures_in_a_row_when_drawn_then_the_bar_has_moved_by_its_speed() {
        let pattern = Pattern::new(WIDTH, HEIGHT);
        let row_below_the_code = code::HEIGHT * WIDTH * BYTES_PER_PIXEL;
        let bar_start = |frame| {
            let mut pixels = vec![0; WIDTH * HEIGHT * BYTES_PER_PIXEL];
            pattern.draw(frame, &mut pixels);
            pixels[row_below_the_code..]
                .as_chunks()
                .0
                .iter()
                .position(|&pixel| pixel == WHITE)
        };

        assert_eq!(bar_start(1), Some(BAR_SPEED));
        assert_eq!(bar_start(2), Some(2 * BAR_SPEED));
    }
}
