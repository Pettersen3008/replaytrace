// SPDX-License-Identifier: MIT

//! The ring: the newest encoded pictures, in memory that is reserved once.
//!
//! The recorder never touches the disk while a game runs, so everything the encoder produces
//! waits here. The ring takes pictures without end and keeps the newest: when it is full, the
//! oldest group of pictures goes. A group is a keyframe and the pictures predicted from it, and
//! it goes as a whole, because its pictures are of no use without its keyframe.
//!
//! # Blocks
//!
//! The memory is a pool of blocks of one size. Pictures are written into a block back to back,
//! each in the form an MP4 file stores it, and a picture that does not fit in what is left of a
//! block starts the next one, so no picture lies in two blocks. A block whose pictures have all
//! been evicted is written again, the one that has waited longest first.
//!
//! # Saving without stopping
//!
//! Writing two minutes of video to a file takes longer than the encoder may wait. So a save
//! does not copy the pictures, and holds no lock while it writes: it takes a [`Tail`], which
//! shares the blocks with the ring. A shared block is never written again, neither by the ring
//! that fills it nor after its pictures were evicted, until the tail lets go of it. The ring
//! goes on in other blocks, which is what the spare blocks of the pool are for.
//!
//! If a tail is held so long that every block is either in the ring or shared, the pool is dry
//! and the ring refuses pictures until a block comes back. It does not overwrite what a tail
//! reads, and it does not give up what it holds.

#![forbid(unsafe_code)]

use core::{
    fmt,
    time::Duration, //
};
use std::{
    collections::VecDeque,
    sync::Arc, //
};

use crate::{
    h264,
    mp4::Sample,
    vulkan, //
};

/// Bytes in a block of the rings the commands use. A larger block wastes more when a save
/// closes it early, and a smaller one would not hold every picture.
pub(crate) const BLOCK_BYTES: usize = 8 << 20;
// A picture has to fit in a block. The encoder writes none that is larger than its own buffer,
// and what a picture takes in the ring differs from that by a byte for each of its few NAL
// units at most.
const _: () = assert!(
    BLOCK_BYTES as u64 > vulkan::BITSTREAM_BYTES,
    "a block is smaller than the largest picture"
);

/// What the bytes of a block hold before a picture is written to them.
///
/// Anything but zero. Memory that is asked for as zeroes is only promised: the kernel hands out
/// a page of it when the page is first written, which for the end of a block can be an hour
/// into a game, when the machine may have none left. Writing another value to every byte makes
/// the whole pool real while the ring is made.
const UNWRITTEN: u8 = 0xFF;

/// Of this many blocks that hold pictures, one more is reserved for the ends of blocks.
///
/// The end of a block stays empty when the next picture does not fit in it. What is lost is
/// less than that picture. Measured on two minutes of the test pattern at 33 Mbit/s, where a
/// keyframe takes 0.1 MB and the other pictures 68 kB, an end is 34 kB on average: 0.4 % of
/// an 8 MiB block. One block in 32 is 3 %, which allows for pictures several times as large.
const BLOCKS_PER_END_BLOCK: usize = 32;

/// Returns how many blocks of `block_bytes` a ring needs to hold `bytes` of pictures.
pub(crate) const fn blocks_for(bytes: u64, block_bytes: usize) -> usize {
    let filled = bytes.div_ceil(block_bytes as u64) as usize;
    filled + filled.div_ceil(BLOCKS_PER_END_BLOCK)
}

/// Why the ring did not take a picture.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    /// What the encoder returned for the picture holds no NAL unit, so there is nothing to
    /// store, and a sample of no bytes is not a picture.
    Empty,
    /// The picture is larger than a block.
    TooLarge,
    /// The picture is predicted from one the ring does not hold: it is not a keyframe, and the
    /// ring is empty or refused the picture before it.
    NoKeyframe,
    /// Every block is in the ring or shared with a tail, so there is none to write to.
    Dry,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "the encoder returned a picture without any H.264 data",
            Self::TooLarge => "the encoder returned a picture larger than a block of memory",
            Self::NoKeyframe => "the picture follows one that was not stored",
            Self::Dry => "a save holds the memory the picture would go to",
        })
    }
}

/// How much a ring holds.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Size {
    /// The most pictures in the ring.
    pub(crate) pictures: usize,
    /// Bytes in a block. No picture may be larger.
    pub(crate) block_bytes: usize,
    /// The most blocks the pictures in the ring lie in, at least one.
    pub(crate) ring_blocks: usize,
    /// Blocks beyond those, for the ring to go on in while tails share the others.
    pub(crate) spare_blocks: usize,
}

/// A block of the pool.
type Block = Box<[u8]>;

/// A picture in the ring.
struct Packet {
    /// When the picture is shown.
    timestamp: Duration,
    /// Whether decoding can start at the picture.
    is_sync: bool,
    /// The block the picture lies in, as an index of [`Ring::blocks`].
    block: usize,
    /// Where in the block it starts.
    offset: usize,
    /// How many bytes it takes.
    size: u32,
}

/// The newest pictures the encoder produced.
///
/// # Invariants
///
/// - `blocks` never changes its length, and each of its indices is in exactly one of `in_use`
///   and `retired`. The three, and `packets`, keep the capacity they were created with, so
///   nothing here allocates after [`Ring::new`].
/// - `packets` holds the pictures in the order they came. The first one is a keyframe, and
///   each picture after it is predicted from pictures that are all there.
/// - A picture lies within its block. The pictures of a block lie back to back in the order
///   they came, and the blocks they lie in are those of `in_use`, in that order, each with at
///   least one picture.
/// - `packets` has at most `picture_limit` entries.
/// - `open` is `Some` only if the last block of `in_use` is shared with no [`Tail`]. It is then
///   how many bytes of that block the pictures take. No other block is written.
pub(crate) struct Ring {
    /// The pool.
    blocks: Vec<Arc<Block>>,
    /// The blocks that hold pictures of the ring, oldest first.
    in_use: VecDeque<usize>,
    /// The blocks that hold none, the one that has waited longest first. A tail may still share
    /// one, which keeps it from being written.
    retired: VecDeque<usize>,
    /// The pictures.
    packets: VecDeque<Packet>,
    /// The most pictures the ring holds.
    picture_limit: usize,
    /// The most blocks the ring keeps in use.
    block_limit: usize,
    /// How much of the last block in use is taken, while that block still takes pictures.
    open: Option<usize>,
    /// Whether the picture offered last was refused, which leaves its group with a hole.
    broken: bool,
}

impl Ring {
    /// Reserves the memory of a ring of `size`, and writes to all of it, so that the system
    /// has handed it over before the first picture comes.
    pub(crate) fn new(size: Size) -> Self {
        let block_count = size.ring_blocks + size.spare_blocks;
        let blocks = (0..block_count)
            .map(|_| Arc::new(vec![UNWRITTEN; size.block_bytes].into_boxed_slice()))
            .collect();

        // INVARIANT: Every block is retired, there is no picture, and nothing is shared.
        Self {
            blocks,
            in_use: VecDeque::with_capacity(block_count),
            retired: (0..block_count).collect(),
            packets: VecDeque::with_capacity(size.pictures),
            picture_limit: size.pictures,
            block_limit: size.ring_blocks,
            open: None,
            broken: false,
        }
    }

    /// Returns a tail with room for everything the ring can hold, so that filling it does not
    /// allocate.
    pub(crate) fn empty_tail(&self) -> Tail {
        Tail {
            blocks: Vec::with_capacity(self.blocks.len()),
            samples: Vec::with_capacity(self.picture_limit),
            places: Vec::with_capacity(self.picture_limit),
        }
    }

    /// Adds one picture, which the encoder wrote as the annex B byte stream `access_unit`, and
    /// evicts the oldest groups if that is what it takes.
    ///
    /// Never allocates. A picture that is refused is not stored, and the ring then refuses the
    /// rest of its group as well, because those pictures are predicted from it. The oldest
    /// group may have been evicted for it all the same, as it would have been for the picture
    /// after it.
    pub(crate) fn push(
        &mut self,
        access_unit: &[u8],
        timestamp: Duration,
        is_sync: bool,
    ) -> Result<(), Error> {
        let result = self.store(access_unit, timestamp, is_sync);
        // INVARIANT: A refused picture leaves a hole in its group. Remembering it keeps the
        // pictures behind the hole out, up to the next keyframe.
        self.broken = result.is_err();
        result
    }

    /// Does what [`Ring::push`] says, short of remembering a refusal.
    fn store(
        &mut self,
        access_unit: &[u8],
        timestamp: Duration,
        is_sync: bool,
    ) -> Result<(), Error> {
        if self.broken && !is_sync {
            return Err(Error::NoKeyframe);
        }
        let stored = h264::length_prefixed_len(access_unit);
        if stored == 0 {
            return Err(Error::Empty);
        }
        let size = u32::try_from(stored).map_err(|_| Error::TooLarge)?;
        if self.blocks.first().is_none_or(|block| stored > block.len()) {
            return Err(Error::TooLarge);
        }

        if self.packets.len() >= self.picture_limit {
            self.evict_group();
        }
        if !self.fits(stored) {
            while self.in_use.len() >= self.block_limit && !self.packets.is_empty() {
                self.evict_group();
            }
        }
        // The ring is empty at the start, and when the group this picture belongs to was
        // itself the oldest and had to go.
        if self.packets.is_empty() && !is_sync {
            return Err(Error::NoKeyframe);
        }
        if !self.fits(stored) {
            let block = self.take_free_block().ok_or(Error::Dry)?;
            // INVARIANT: The block is free, so no tail shares it, and it leaves `retired` as it
            // enters `in_use`. The picture written below is its first.
            self.in_use.push_back(block);
            self.open = Some(0);
        }

        let (Some(&block), Some(offset)) = (self.in_use.back(), self.open) else {
            return Err(Error::Dry);
        };
        let end = offset + stored;
        // By the type invariant no tail shares the open block, so it can be written.
        let written = self
            .blocks
            .get_mut(block)
            .and_then(Arc::get_mut)
            .and_then(|bytes| bytes.get_mut(offset..end))
            .and_then(|room| h264::write_length_prefixed(access_unit, room));
        if written != Some(stored) {
            return Err(Error::Dry);
        }

        // INVARIANT: The picture was written right behind the ones in its block and within
        // the block, which is the last one in use. A picture that is not a keyframe follows
        // one that was stored, as checked above. Evicting made room in `packets`.
        self.open = Some(end);
        self.packets.push_back(Packet {
            timestamp,
            is_sync,
            block,
            offset,
            size,
        });
        Ok(())
    }

    /// Returns whether a picture of `stored` bytes fits in the block being written.
    fn fits(&self, stored: usize) -> bool {
        let block_bytes = self.blocks.first().map_or(0, |block| block.len());
        self.open.is_some_and(|used| used + stored <= block_bytes)
    }

    /// Returns whether block `block` holds no picture of the ring and is shared with no tail.
    fn is_free(&self, block: usize) -> bool {
        self.blocks
            .get(block)
            .is_some_and(|block| Arc::strong_count(block) == 1)
    }

    /// Returns whether there is a block the ring can start to write.
    ///
    /// After [`Error::Dry`] it tells when it is worth offering a picture again.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "for the recorder, which a later commit adds")
    )]
    pub(crate) fn has_free_block(&self) -> bool {
        self.retired.iter().any(|&block| self.is_free(block))
    }

    /// Takes the free block that has waited longest out of `retired`.
    fn take_free_block(&mut self) -> Option<usize> {
        let position = self.retired.iter().position(|&block| self.is_free(block))?;
        self.retired.remove(position)
    }

    /// Evicts the oldest group: the first picture and those up to the next keyframe.
    fn evict_group(&mut self) {
        let mut is_first = true;
        while let Some(packet) = self.packets.front() {
            if packet.is_sync && !is_first {
                break;
            }
            is_first = false;

            let block = packet.block;
            self.packets.pop_front();
            if self.packets.front().is_none_or(|next| next.block != block) {
                // INVARIANT: The block holds no picture any more, so it leaves `in_use`, where
                // it was the oldest. If it was also the newest, it was the one being written.
                self.in_use.pop_front();
                self.retired.push_back(block);
                if self.in_use.is_empty() {
                    self.open = None;
                }
            }
        }
        // INVARIANT: The loop stopped at a keyframe or emptied the ring, so what is left
        // starts with a keyframe.
    }

    /// Fills `tail` with everything the ring holds.
    ///
    /// Copies no picture: the tail shares the blocks. Does not allocate if `tail` is from
    /// [`Ring::empty_tail`].
    pub(crate) fn tail(&mut self, tail: &mut Tail) {
        tail.release();
        let blocks = self
            .in_use
            .iter()
            .filter_map(|&block| self.blocks.get(block));
        tail.blocks.extend(blocks.map(Arc::clone));

        // By the type invariant the pictures lie in the blocks in use, in their order.
        let mut ordinal = 0;
        let mut previous = None;
        for packet in &self.packets {
            if previous.is_some_and(|previous| previous != packet.block) {
                ordinal += 1;
            }
            previous = Some(packet.block);
            tail.samples.push(Sample {
                timestamp: packet.timestamp,
                size: packet.size,
                is_sync: packet.is_sync,
            });
            tail.places.push(Place {
                block: ordinal,
                start: packet.offset,
                end: packet.offset + packet.size as usize,
            });
        }

        // INVARIANT: The tail now shares every block in use, the one being written among
        // them, so that block takes no more pictures. The next one starts another block.
        self.open = None;
    }

    /// Returns how many pictures the ring holds.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "for the recorder, which a later commit adds")
    )]
    pub(crate) fn pictures(&self) -> usize {
        self.packets.len()
    }

    /// Returns the time from the first picture in the ring to the last.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "for the recorder, which a later commit adds")
    )]
    pub(crate) fn span(&self) -> Duration {
        match (self.packets.front(), self.packets.back()) {
            (Some(first), Some(last)) => last.timestamp.saturating_sub(first.timestamp),
            _ => Duration::ZERO,
        }
    }

    /// Returns how many blocks hold pictures of the ring.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "for the recorder, which a later commit adds")
    )]
    pub(crate) fn blocks_in_use(&self) -> usize {
        self.in_use.len()
    }
}

/// Where a picture of a [`Tail`] lies.
struct Place {
    /// The block, as an index of [`Tail::blocks`].
    block: usize,
    /// Where in the block the picture starts.
    start: usize,
    /// Where in the block it ends.
    end: usize,
}

/// What a ring held at one moment, readable for as long as it is kept, whatever the ring does
/// in the meantime.
///
/// # Invariants
///
/// - `samples` and `places` describe the same pictures, in the order they were encoded. The
///   first one is a keyframe.
/// - The pictures lie in `blocks` in that order, back to back within each block.
/// - No block in `blocks` is written while it is there.
pub(crate) struct Tail {
    /// The blocks the pictures lie in, oldest first, shared with the ring.
    blocks: Vec<Arc<Block>>,
    /// What each picture is.
    samples: Vec<Sample>,
    /// Where each picture lies.
    places: Vec<Place>,
}

impl Tail {
    /// Returns what is known about each picture, in encoding order.
    pub(crate) fn samples(&self) -> &[Sample] {
        &self.samples
    }

    /// Returns the index of the picture a clip has to start at to show what was on screen at
    /// `point`: the last keyframe at or before it.
    ///
    /// If the tail does not reach back to `point`, that is its first picture.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "for the recorder, which a later commit adds")
    )]
    pub(crate) fn start_at(&self, point: Duration) -> usize {
        self.samples
            .iter()
            .rposition(|sample| sample.is_sync && sample.timestamp <= point)
            .unwrap_or(0)
    }

    /// Returns the bytes of the pictures from index `from` on, in as many pieces as there are
    /// blocks they lie in.
    pub(crate) fn pieces(&self, from: usize) -> Vec<&[u8]> {
        self.places
            .get(from..)
            .unwrap_or_default()
            .chunk_by(|place, next| place.block == next.block)
            .filter_map(|run| {
                let (first, last) = (run.first()?, run.last()?);
                // By the type invariant the pictures of a block lie back to back.
                self.blocks.get(first.block)?.get(first.start..last.end)
            })
            .collect()
    }

    /// Forgets the pictures and lets go of the blocks, which the ring can then write again.
    pub(crate) fn release(&mut self) {
        // INVARIANT: The tail describes no picture and shares no block.
        self.blocks.clear();
        self.samples.clear();
        self.places.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes a picture of the tests takes in the ring: a NAL unit of four bytes and its length.
    const STORED: usize = h264::LENGTH_SIZE + 4;
    /// Pictures that fit in a block of the tests.
    const PICTURES_PER_BLOCK: usize = 2;
    /// Pictures in a group of the tests.
    const GROUP: u64 = 4;
    /// Time between two pictures of the tests.
    const INTERVAL: Duration = Duration::from_millis(250);

    /// Returns a ring of blocks that take two test pictures each.
    fn ring(pictures: usize, ring_blocks: usize, spare_blocks: usize) -> Ring {
        Ring::new(Size {
            pictures,
            block_bytes: PICTURES_PER_BLOCK * STORED,
            ring_blocks,
            spare_blocks,
        })
    }

    /// Returns what picture `number` takes in the ring: a NAL unit that names it.
    fn stored(number: u64) -> [u8; STORED] {
        let [.., high, low] = number.to_be_bytes();
        [0, 0, 0, 4, 0x65, high, low, 0xFF]
    }

    /// Offers picture `number` to `ring`. Every [`GROUP`]th picture is a keyframe.
    fn push(ring: &mut Ring, number: u64) -> Result<(), Error> {
        let [.., high, low] = number.to_be_bytes();
        let access_unit = [0, 0, 0, 1, 0x65, high, low, 0xFF];
        let timestamp = INTERVAL * number as u32;
        ring.push(&access_unit, timestamp, number.is_multiple_of(GROUP))
    }

    /// Returns the numbers of the pictures in `ring`, read back from their bytes.
    fn numbers(ring: &mut Ring) -> Vec<u64> {
        let mut tail = ring.empty_tail();
        ring.tail(&mut tail);
        numbers_from(&tail, 0)
    }

    /// Returns the numbers of the pictures of `tail` from index `from` on, read back from
    /// their bytes.
    fn numbers_from(tail: &Tail, from: usize) -> Vec<u64> {
        tail.pieces(from)
            .concat()
            .as_chunks::<STORED>()
            .0
            .iter()
            .map(|&[.., high, low, _]| u64::from(u16::from_be_bytes([high, low])))
            .collect()
    }

    #[test]
    fn given_room_when_a_picture_is_added_then_it_is_stored_behind_its_length() {
        let mut ring = ring(4, 2, 0);

        let result = push(&mut ring, 0);

        assert_eq!(result, Ok(()));
        let mut tail = ring.empty_tail();
        ring.tail(&mut tail);
        assert_eq!(tail.pieces(0), [stored(0)]);
        assert_eq!(tail.samples().len(), 1);
        let sample = &tail.samples()[0];
        assert_eq!(sample.size as usize, STORED);
        assert_eq!(sample.timestamp, Duration::ZERO);
        assert!(sample.is_sync);
    }

    #[test]
    fn given_a_full_ring_when_a_packet_arrives_then_the_oldest_group_is_evicted() {
        let mut ring = ring(8, 4, 0);
        for number in 0..8 {
            assert_eq!(push(&mut ring, number), Ok(()));
        }

        let result = push(&mut ring, 8);

        assert_eq!(result, Ok(()));
        assert_eq!(numbers(&mut ring), [4, 5, 6, 7, 8]);
    }

    #[test]
    fn given_a_picture_that_does_not_fit_the_end_of_a_block_when_added_then_it_starts_the_next() {
        let mut ring = ring(8, 4, 0);
        assert_eq!(push(&mut ring, 0), Ok(()));
        // Twelve bytes, where eight are left in the block.
        let larger = [0, 0, 1, 0x41, 1, 2, 3, 4, 5, 6, 7];

        let result = ring.push(&larger, INTERVAL, false);

        assert_eq!(result, Ok(()));
        assert_eq!(ring.blocks_in_use(), 2);
        let mut tail = ring.empty_tail();
        ring.tail(&mut tail);
        let pieces = tail.pieces(0);
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0], stored(0));
        assert_eq!(pieces[1], [0, 0, 0, 8, 0x41, 1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn given_the_last_block_of_the_pool_is_full_when_a_picture_arrives_then_the_first_is_reused() {
        // Two blocks and no limit on pictures that matters: the blocks are what runs out.
        let mut ring = ring(100, 2, 0);
        for number in 0..4 {
            assert_eq!(push(&mut ring, number), Ok(()));
        }

        // The first group filled both blocks, so all of it goes to make room for the second.
        for number in 4..7 {
            assert_eq!(push(&mut ring, number), Ok(()));
        }

        assert_eq!(numbers(&mut ring), [4, 5, 6]);
        assert_eq!(ring.blocks_in_use(), 2);
    }

    #[test]
    fn given_a_point_before_the_oldest_picture_when_a_tail_is_cut_then_it_starts_at_the_oldest() {
        let mut ring = ring(8, 4, 0);
        for number in 0..10 {
            assert_eq!(push(&mut ring, number), Ok(()));
        }
        let mut tail = ring.empty_tail();
        ring.tail(&mut tail);

        // Picture 4 is the oldest left, and the point is where picture 1 was.
        let start = tail.start_at(INTERVAL);

        assert_eq!(start, 0);
        assert_eq!(numbers_from(&tail, start), [4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn given_a_point_inside_a_group_when_a_tail_is_cut_then_it_starts_at_the_keyframe_before() {
        let mut ring = ring(16, 8, 0);
        for number in 0..11 {
            assert_eq!(push(&mut ring, number), Ok(()));
        }
        let mut tail = ring.empty_tail();
        ring.tail(&mut tail);

        let inside_second_group = tail.start_at(INTERVAL * 6);
        let on_third_keyframe = tail.start_at(INTERVAL * 8);

        assert_eq!(
            numbers_from(&tail, inside_second_group),
            [4, 5, 6, 7, 8, 9, 10]
        );
        assert_eq!(numbers_from(&tail, on_third_keyframe), [8, 9, 10]);
    }

    #[test]
    fn given_a_block_held_by_a_tail_when_the_ring_needs_one_then_it_waits_for_the_tail() {
        // Two blocks for the ring and one to spare.
        let mut ring = ring(100, 2, 1);
        for number in 0..4 {
            assert_eq!(push(&mut ring, number), Ok(()));
        }
        let mut tail = ring.empty_tail();
        ring.tail(&mut tail);

        // The spare block takes the next two pictures, and the group the tail holds is evicted
        // for them. After that every block is the ring's or the tail's.
        assert_eq!(push(&mut ring, 4), Ok(()));
        assert_eq!(push(&mut ring, 5), Ok(()));
        assert!(!ring.has_free_block());
        let refused = push(&mut ring, 6);

        assert_eq!(refused, Err(Error::Dry));
        assert_eq!(numbers(&mut ring), [4, 5]);
        assert_eq!(numbers_from(&tail, 0), [0, 1, 2, 3]);

        tail.release();

        assert!(ring.has_free_block());
        assert_eq!(push(&mut ring, 8), Ok(()));
        assert_eq!(numbers(&mut ring), [4, 5, 8]);
    }

    #[test]
    fn given_a_tail_when_the_ring_goes_on_for_long_then_the_tail_reads_what_it_read_at_first() {
        let mut ring = ring(8, 4, 4);
        for number in 0..7 {
            assert_eq!(push(&mut ring, number), Ok(()));
        }
        let mut tail = ring.empty_tail();
        ring.tail(&mut tail);

        // Far more than the pool holds. Most of it is refused, and none of it may land in a
        // block of the tail.
        for number in 7..200 {
            let _ = push(&mut ring, number);
        }

        assert_eq!(numbers_from(&tail, 0), [0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn given_a_refused_picture_when_the_rest_of_its_group_arrives_then_it_is_refused_as_well() {
        let mut ring = ring(16, 8, 0);
        assert_eq!(push(&mut ring, 0), Ok(()));
        assert_eq!(ring.push(&[], INTERVAL, false), Err(Error::Empty));

        let after_the_hole = push(&mut ring, 2);
        let next_keyframe = push(&mut ring, 4);
        let after_the_keyframe = push(&mut ring, 5);

        assert_eq!(after_the_hole, Err(Error::NoKeyframe));
        assert_eq!(next_keyframe, Ok(()));
        assert_eq!(after_the_keyframe, Ok(()));
        assert_eq!(numbers(&mut ring), [0, 4, 5]);
    }

    #[test]
    fn given_an_empty_ring_when_a_picture_that_is_no_keyframe_arrives_then_it_is_refused() {
        let mut ring = ring(16, 8, 0);

        let result = push(&mut ring, 1);

        assert_eq!(result, Err(Error::NoKeyframe));
        assert_eq!(ring.pictures(), 0);
    }

    #[test]
    fn given_a_picture_without_a_nal_unit_when_added_then_it_is_refused_as_empty() {
        let mut ring = ring(16, 8, 0);
        // No start code, and a start code with nothing but zero bytes behind it.
        let without_nal_unit: [&[u8]; 3] = [&[], &[0x65, 0x11, 0x22], &[0, 0, 0, 1, 0, 0]];

        for access_unit in without_nal_unit {
            let result = ring.push(access_unit, Duration::ZERO, true);

            assert_eq!(result, Err(Error::Empty));
            assert_eq!(ring.pictures(), 0);
        }
    }

    #[test]
    fn given_a_picture_larger_than_a_block_when_added_then_it_is_refused_and_nothing_is_evicted() {
        let mut ring = ring(4, 2, 0);
        for number in 0..4 {
            assert_eq!(push(&mut ring, number), Ok(()));
        }
        let larger_than_a_block = [0, 0, 1, 0x65, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];

        let result = ring.push(&larger_than_a_block, INTERVAL * 4, true);

        assert_eq!(result, Err(Error::TooLarge));
        assert_eq!(numbers(&mut ring), [0, 1, 2, 3]);
    }

    #[test]
    fn given_pictures_when_the_ring_is_asked_what_it_holds_then_it_counts_them_and_their_time() {
        let mut ring = ring(8, 4, 0);
        for number in 0..10 {
            assert_eq!(push(&mut ring, number), Ok(()));
        }

        assert_eq!(ring.pictures(), 6);
        assert_eq!(ring.span(), INTERVAL * 5);
    }

    #[test]
    fn given_an_amount_of_pictures_when_blocks_are_counted_then_block_ends_are_allowed_for() {
        // 33 blocks hold the bytes, and two more make up for their ends.
        assert_eq!(blocks_for(33 * 1024 - 1, 1024), 33 + 2);
    }
}
