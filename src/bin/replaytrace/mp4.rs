// SPDX-License-Identifier: MIT

//! A minimal MP4 writer: one H.264 video track.
//!
//! The file is `ftyp`, `moov`, `mdat`, in that order. The index (`moov`) can come before the data
//! it describes because the whole clip is encoded before the file is written, so every sample
//! size is known. A player can then start as soon as it has the head of the file.
//!
//! All samples sit in one chunk right behind the `mdat` header. The file then has a single chunk
//! offset, which is small, so the 64-bit offset table (`co64`) is never needed. The size of `mdat`
//! is a 32-bit one, which limits a file to the [`MAX_SAMPLE_BYTES`] the longest clip stays under.
//!
//! Box layouts are those of ISO/IEC 14496-12:2015, the ISO base media file format, which the
//! comments call part 12. What is specific to H.264 is from ISO/IEC 14496-15:2017, part 15.

#![forbid(unsafe_code)]

use core::time::Duration;
use std::io::{
    self,
    Write, //
};

use crate::{
    h264,
    stream, //
};

/// Time units per second, for the movie and for the track (`timescale`, part 12 clauses 8.2.2
/// and 8.4.2).
///
/// 90 kHz is the clock of MPEG video. A frame at 24, 25, 30, 50 or 60 Hz lasts a whole number of
/// its ticks.
const TIMESCALE: u32 = 90_000;
/// Nanoseconds per second, the unit of [`Duration`].
const NANOS_PER_SECOND: u128 = 1_000_000_000;

/// Size of the `size` field that starts a box (part 12 clause 4.2).
const SIZE_FIELD: usize = 4;
/// Size of a box header: `size` and `type` (part 12 clause 4.2).
const BOX_HEADER: usize = 8;
/// The most bytes of samples a file holds: what fits in an `mdat` box with a 32-bit `size`
/// (part 12 clause 4.2). More would take the 64-bit `largesize`, which this writer does not
/// write and [`write`] refuses.
pub(crate) const MAX_SAMPLE_BYTES: u64 = u32::MAX as u64 - BOX_HEADER as u64;

/// `major_brand` and first compatible brand: the base format itself (part 12 annex E).
const BRAND_ISOM: &[u8; 4] = b"isom";
/// `minor_version` of the major brand. It informs only, and this is the value FFmpeg writes.
const MINOR_VERSION: u32 = 0x200;
/// The brands a reader may rely on: two editions of the base format, H.264 video (part 15
/// annex E) and MP4 version 1.
const COMPATIBLE_BRANDS: [&[u8; 4]; 4] = [BRAND_ISOM, b"iso2", b"avc1", b"mp41"];

/// 1.0 as 16.16 fixed point: the playback rate, a matrix scale and the unit of track sizes.
const FIXED_16_16_ONE: u32 = 0x0001_0000;
/// 1.0 as 8.8 fixed point: full volume in `mvhd`.
const FIXED_8_8_ONE: u16 = 0x0100;
/// 1.0 as 2.30 fixed point: the last element of a transformation matrix.
const FIXED_2_30_ONE: u32 = 0x4000_0000;
/// The matrix that shows the video as it is (part 12 clause 8.2.2).
const UNITY_MATRIX: [u32; 9] = [
    FIXED_16_16_ONE,
    0,
    0,
    0,
    FIXED_16_16_ONE,
    0,
    0,
    0,
    FIXED_2_30_ONE,
];

/// `track_ID` of the only track. Zero is not allowed (part 12 clause 8.3.2).
const TRACK_ID: u32 = 1;
/// `tkhd` flags `track_enabled` and `track_in_movie` (part 12 clause 8.3.2).
const TRACK_ENABLED_IN_MOVIE: u32 = 0x1 | 0x2;
/// `language` of `mdhd`: "und", undetermined, as three five-bit letters of ISO 639-2, each
/// minus 0x60 (part 12 clause 8.4.2).
const LANGUAGE_UNDETERMINED: u16 = 0x55C4;
/// `handler_type` of a video track (part 12 clause 12.1.1).
const HANDLER_VIDEO: &[u8; 4] = b"vide";
/// `name` of the handler, which is for people who inspect the file. Null-terminated.
const HANDLER_NAME: &[u8] = b"ReplayTrace video\0";
/// The flag every `vmhd` box carries (part 12 clause 12.1.2).
const VIDEO_MEDIA_HEADER_FLAGS: u32 = 1;
/// `dref` entry flag: the media data is in this file (part 12 clause 8.7.2).
const DATA_IN_THIS_FILE: u32 = 1;
/// `data_reference_index` of the samples: the one entry of `dref`, counted from one.
const DATA_REFERENCE_INDEX: u16 = 1;

/// Reserved bytes that start every sample entry (part 12 clause 8.5.2.2).
const SAMPLE_ENTRY_RESERVED: usize = 6;
/// Bytes of `pre_defined` and `reserved` fields before the size of a visual sample entry
/// (part 12 clause 12.1.3).
const VISUAL_ENTRY_PRE_DEFINED: usize = 16;
/// 72 dots per inch as 16.16 fixed point, the resolution part 12 clause 12.1.3 asks for.
const RESOLUTION_72_DPI: u32 = 72 << 16;
/// `frame_count`: each sample is one frame (part 12 clause 12.1.3).
const FRAMES_PER_SAMPLE: u16 = 1;
/// Bytes of `compressorname`, a name for display that is left empty (part 12 clause 12.1.3).
const COMPRESSOR_NAME: usize = 32;
/// `depth` of colour video without alpha (part 12 clause 12.1.3).
const DEPTH_COLOR: u16 = 0x0018;
/// The last `pre_defined` of a visual sample entry, which is -1 (part 12 clause 12.1.3).
const VISUAL_ENTRY_PRE_DEFINED_END: u16 = u16::MAX;

/// `configurationVersion` of the decoder configuration (part 15 clause 5.3.3.1.2).
const CONFIGURATION_VERSION: u8 = 1;
/// The six reserved one-bits above `lengthSizeMinusOne` and above `chroma_format`.
const RESERVED_6_BITS: u8 = 0b1111_1100;
/// The three reserved one-bits above `numOfSequenceParameterSets`.
const RESERVED_3_BITS: u8 = 0b1110_0000;
/// The five reserved one-bits above each bit depth.
const RESERVED_5_BITS: u8 = 0b1111_1000;
/// How many of each parameter set the stream has.
const PARAMETER_SET_COUNT: u8 = 1;
/// `chroma_format_idc` of 4:2:0 video (H.264 table 6-1).
const CHROMA_FORMAT_420: u8 = 1;
/// `bit_depth_luma_minus8` and `bit_depth_chroma_minus8` of 8-bit video.
const BIT_DEPTH_MINUS_8: u8 = 0;

/// `colour_type` of a `colr` box that carries H.273 code points (part 12 clause 12.1.5).
const COLOR_TYPE_NCLX: &[u8; 4] = b"nclx";
/// Position of `full_range_flag` in its byte. The seven bits below it are reserved.
const FULL_RANGE_SHIFT: u32 = 7;

/// The `entry_count` of a table with a single entry, and the number of that entry where
/// entries are counted from one. The file has one data reference (part 12 clause 8.7.2), one
/// sample description (clause 8.5.2) and one chunk (clauses 8.7.4 and 8.7.5).
const FIRST_AND_ONLY: u32 = 1;
/// The number of the first sample: samples are counted from one (part 12 clause 8.6.2).
const FIRST_SAMPLE_NUMBER: u32 = 1;

/// The `pre_defined` words that end `mvhd` (part 12 clause 8.2.2).
const MOVIE_HEADER_PRE_DEFINED_WORDS: usize = 6;
/// The `reserved` words of `hdlr` (part 12 clause 8.4.3).
const HANDLER_RESERVED_WORDS: usize = 3;
/// The components of `opcolor` in `vmhd`: red, green and blue (part 12 clause 12.1.2).
const OPCOLOR_COMPONENTS: usize = 3;

// A visual sample entry holds each side of the picture in 16 bits.
const _: () = assert!(stream::WIDTH <= u16::MAX as u32, "the width does not fit");
const _: () = assert!(stream::HEIGHT <= u16::MAX as u32, "the height does not fit");

/// One encoded picture of the track.
#[derive(Debug)]
pub(crate) struct Sample {
    /// When the picture is shown, on any clock that does not run backwards.
    pub(crate) timestamp: Duration,
    /// Number of bytes the picture takes in the file.
    pub(crate) size: u32,
    /// Whether decoding can start at this picture.
    pub(crate) is_sync: bool,
}

/// What goes into the file.
pub(crate) struct Track<'a> {
    /// The sequence parameter set, as one NAL unit.
    pub(crate) sps: &'a [u8],
    /// The picture parameter set, as one NAL unit.
    pub(crate) pps: &'a [u8],
    /// The pictures in decoding order, which is also the order they are shown in.
    pub(crate) samples: &'a [Sample],
    /// The bytes of all samples in order, each sample a run of NAL units behind their lengths
    /// of [`h264::LENGTH_SIZE`] bytes. They come in as many pieces as they lie in memory, and
    /// where one piece ends and the next begins says nothing about the samples.
    pub(crate) data: &'a [&'a [u8]],
    /// When the last picture stops being shown, on the clock of the timestamps.
    pub(crate) end: Duration,
}

/// When and for how long each sample is shown, in ticks of [`TIMESCALE`].
struct Timing {
    /// Runs of samples with the same duration, as `stts` stores them: how many, and how long.
    runs: Vec<(u32, u32)>,
    /// Duration of the whole track.
    total: u32,
}

impl Timing {
    /// Derives the durations from the timestamps of `track`.
    ///
    /// A sample lasts until the next one is shown, and the last one until the track ends. Each
    /// timestamp is rounded to a tick by itself, so the rounding does not add up over a clip.
    fn of(track: &Track<'_>) -> io::Result<Self> {
        let first = track
            .samples
            .first()
            .ok_or_else(|| invalid("a track needs at least one sample"))?;
        let ticks = |time: Duration| {
            let since_first = time
                .checked_sub(first.timestamp)
                .ok_or_else(|| invalid("a timestamp is earlier than the first one"))?;
            let ticks = (since_first.as_nanos() * u128::from(TIMESCALE) + NANOS_PER_SECOND / 2)
                / NANOS_PER_SECOND;
            u32::try_from(ticks).map_err(|_| invalid("the clip is too long for 32-bit durations"))
        };

        let ends = track
            .samples
            .iter()
            .skip(1)
            .map(|sample| sample.timestamp)
            .chain([track.end]);
        let mut runs: Vec<(u32, u32)> = Vec::new();
        let mut start = 0;
        for end in ends {
            let end = ticks(end)?;
            let duration = end
                .checked_sub(start)
                .ok_or_else(|| invalid("the timestamps go backwards"))?;
            match runs.last_mut() {
                Some((count, run_duration)) if *run_duration == duration => *count += 1,
                _ => runs.push((1, duration)),
            }
            start = end;
        }

        Ok(Self { runs, total: start })
    }
}

/// Writes `track` to `out` as an MP4 file.
pub(crate) fn write(track: &Track<'_>, out: &mut impl Write) -> io::Result<()> {
    let sample_bytes: u64 = track
        .samples
        .iter()
        .map(|sample| u64::from(sample.size))
        .sum();
    let data_bytes: u64 = track.data.iter().map(|piece| piece.len() as u64).sum();
    if sample_bytes != data_bytes {
        return Err(invalid("the sample sizes do not add up to the data"));
    }
    let timing = Timing::of(track)?;

    let mut file_type = Vec::new();
    boxed(&mut file_type, b"ftyp", |out| {
        out.extend_from_slice(BRAND_ISOM);
        put_u32(out, MINOR_VERSION);
        for brand in COMPATIBLE_BRANDS {
            out.extend_from_slice(brand);
        }
        Ok(())
    })?;

    let (mut movie, chunk_offset_at) = movie(track, &timing)?;
    let data_header = media_data_header(sample_bytes)?;

    // The offset is counted from the start of the file (part 12 clause 8.7.5), and the samples
    // start right behind the header of `mdat`.
    let chunk_offset = u32::try_from(file_type.len() + movie.len() + data_header.len())
        .map_err(|_| invalid("the index is too large for a 32-bit chunk offset"))?;
    movie
        .get_mut(chunk_offset_at..chunk_offset_at + size_of::<u32>())
        .ok_or_else(|| invalid("the chunk offset lies outside the index"))?
        .copy_from_slice(&chunk_offset.to_be_bytes());

    out.write_all(&file_type)?;
    out.write_all(&movie)?;
    out.write_all(&data_header)?;
    track.data.iter().try_for_each(|piece| out.write_all(piece))
}

/// Returns the header of an `mdat` box for `payload` bytes of samples, or an error if they are
/// more than [`MAX_SAMPLE_BYTES`].
fn media_data_header(payload: u64) -> io::Result<[u8; BOX_HEADER]> {
    let size = u32::try_from(payload + BOX_HEADER as u64)
        .map_err(|_| invalid("the clip is larger than an MP4 box with a 32-bit size holds"))?;

    let mut header = [0; BOX_HEADER];
    let (size_field, kind) = header.split_at_mut(SIZE_FIELD);
    size_field.copy_from_slice(&size.to_be_bytes());
    kind.copy_from_slice(b"mdat");
    Ok(header)
}

/// Builds the `moov` box. Also returns where in it the chunk offset is, which is only known
/// once the size of the box is.
fn movie(track: &Track<'_>, timing: &Timing) -> io::Result<(Vec<u8>, usize)> {
    let mut chunk_offset_at = 0;
    let mut out = Vec::new();

    boxed(&mut out, b"moov", |out| {
        movie_header(out, timing.total)?;
        boxed(out, b"trak", |out| {
            track_header(out, timing.total)?;
            boxed(out, b"mdia", |out| {
                media_header(out, timing.total)?;
                handler(out)?;
                boxed(out, b"minf", |out| {
                    video_media_header(out)?;
                    data_information(out)?;
                    boxed(out, b"stbl", |out| {
                        sample_description(out, track)?;
                        time_to_sample(out, &timing.runs)?;
                        sync_samples(out, track.samples)?;
                        sample_to_chunk(out, track.samples)?;
                        sample_sizes(out, track.samples)?;
                        chunk_offset_at = chunk_offsets(out)?;
                        Ok(())
                    })
                })
            })
        })
    })?;

    Ok((out, chunk_offset_at))
}

/// `mvhd`, part 12 clause 8.2.2.
fn movie_header(out: &mut Vec<u8>, duration: u32) -> io::Result<()> {
    full_box(out, b"mvhd", 0, |out| {
        put_u32(out, 0); // creation_time: not recorded
        put_u32(out, 0); // modification_time: not recorded
        put_u32(out, TIMESCALE);
        put_u32(out, duration);
        put_u32(out, FIXED_16_16_ONE); // rate
        put_u16(out, FIXED_8_8_ONE); // volume
        put_u16(out, 0); // reserved
        put_u32(out, 0); // reserved
        put_u32(out, 0); // reserved
        for element in UNITY_MATRIX {
            put_u32(out, element);
        }
        for _pre_defined in 0..MOVIE_HEADER_PRE_DEFINED_WORDS {
            put_u32(out, 0);
        }
        put_u32(out, TRACK_ID + 1); // next_track_ID
        Ok(())
    })
}

/// `tkhd`, part 12 clause 8.3.2.
fn track_header(out: &mut Vec<u8>, duration: u32) -> io::Result<()> {
    full_box(out, b"tkhd", TRACK_ENABLED_IN_MOVIE, |out| {
        put_u32(out, 0); // creation_time: not recorded
        put_u32(out, 0); // modification_time: not recorded
        put_u32(out, TRACK_ID);
        put_u32(out, 0); // reserved
        put_u32(out, duration); // in the movie's timescale, which is the track's
        put_u32(out, 0); // reserved
        put_u32(out, 0); // reserved
        put_u16(out, 0); // layer
        put_u16(out, 0); // alternate_group
        put_u16(out, 0); // volume: a video track has none
        put_u16(out, 0); // reserved
        for element in UNITY_MATRIX {
            put_u32(out, element);
        }
        put_u32(out, stream::WIDTH * FIXED_16_16_ONE);
        put_u32(out, stream::HEIGHT * FIXED_16_16_ONE);
        Ok(())
    })
}

/// `mdhd`, part 12 clause 8.4.2.
fn media_header(out: &mut Vec<u8>, duration: u32) -> io::Result<()> {
    full_box(out, b"mdhd", 0, |out| {
        put_u32(out, 0); // creation_time: not recorded
        put_u32(out, 0); // modification_time: not recorded
        put_u32(out, TIMESCALE);
        put_u32(out, duration);
        put_u16(out, LANGUAGE_UNDETERMINED);
        put_u16(out, 0); // pre_defined
        Ok(())
    })
}

/// `hdlr`, part 12 clause 8.4.3.
fn handler(out: &mut Vec<u8>) -> io::Result<()> {
    full_box(out, b"hdlr", 0, |out| {
        put_u32(out, 0); // pre_defined
        out.extend_from_slice(HANDLER_VIDEO);
        for _reserved in 0..HANDLER_RESERVED_WORDS {
            put_u32(out, 0);
        }
        out.extend_from_slice(HANDLER_NAME);
        Ok(())
    })
}

/// `vmhd`, part 12 clause 12.1.2.
fn video_media_header(out: &mut Vec<u8>) -> io::Result<()> {
    full_box(out, b"vmhd", VIDEO_MEDIA_HEADER_FLAGS, |out| {
        put_u16(out, 0); // graphicsmode: copy
        for _opcolor in 0..OPCOLOR_COMPONENTS {
            put_u16(out, 0);
        }
        Ok(())
    })
}

/// `dinf` with a `dref` that says the samples are in this file, part 12 clauses 8.7.1 and 8.7.2.
fn data_information(out: &mut Vec<u8>) -> io::Result<()> {
    boxed(out, b"dinf", |out| {
        full_box(out, b"dref", 0, |out| {
            put_u32(out, FIRST_AND_ONLY); // entry_count
            full_box(out, b"url ", DATA_IN_THIS_FILE, |_| Ok(()))
        })
    })
}

/// `stsd` with the `avc1` sample entry, part 12 clauses 8.5.2 and 12.1.3, part 15 clause 5.4.2.
fn sample_description(out: &mut Vec<u8>, track: &Track<'_>) -> io::Result<()> {
    full_box(out, b"stsd", 0, |out| {
        put_u32(out, FIRST_AND_ONLY); // entry_count
        boxed(out, b"avc1", |out| {
            out.extend_from_slice(&[0; SAMPLE_ENTRY_RESERVED]);
            put_u16(out, DATA_REFERENCE_INDEX);
            out.extend_from_slice(&[0; VISUAL_ENTRY_PRE_DEFINED]);
            put_u16(out, stream::WIDTH as u16);
            put_u16(out, stream::HEIGHT as u16);
            put_u32(out, RESOLUTION_72_DPI); // horizresolution
            put_u32(out, RESOLUTION_72_DPI); // vertresolution
            put_u32(out, 0); // reserved
            put_u16(out, FRAMES_PER_SAMPLE);
            out.extend_from_slice(&[0; COMPRESSOR_NAME]);
            put_u16(out, DEPTH_COLOR);
            put_u16(out, VISUAL_ENTRY_PRE_DEFINED_END);
            decoder_configuration(out, track)?;
            color_information(out)
        })
    })
}

/// `avcC`, the `AVCDecoderConfigurationRecord` of part 15 clause 5.3.3.1.
fn decoder_configuration(out: &mut Vec<u8>, track: &Track<'_>) -> io::Result<()> {
    // A sequence parameter set starts with the NAL unit header, `profile_idc`, the constraint
    // flags and `level_idc`, one byte each (H.264 clauses 7.3.1 and 7.3.2.1.1).
    let &[_, profile, constraints, level, ..] = track.sps else {
        return Err(invalid("the sequence parameter set is too short"));
    };
    let length = |set: &[u8]| {
        u16::try_from(set.len()).map_err(|_| invalid("a parameter set is longer than 64 KiB"))
    };
    let (sps_length, pps_length) = (length(track.sps)?, length(track.pps)?);

    boxed(out, b"avcC", |out| {
        out.push(CONFIGURATION_VERSION);
        out.push(profile); // AVCProfileIndication
        out.push(constraints); // profile_compatibility
        out.push(level); // AVCLevelIndication
        out.push(RESERVED_6_BITS | (h264::LENGTH_SIZE - 1) as u8); // lengthSizeMinusOne
        out.push(RESERVED_3_BITS | PARAMETER_SET_COUNT);
        put_u16(out, sps_length);
        out.extend_from_slice(track.sps);
        out.push(PARAMETER_SET_COUNT);
        put_u16(out, pps_length);
        out.extend_from_slice(track.pps);
        // The record of a High profile stream, which this one is, goes on to say what the
        // samples look like.
        out.push(RESERVED_6_BITS | CHROMA_FORMAT_420);
        out.push(RESERVED_5_BITS | BIT_DEPTH_MINUS_8); // bit_depth_luma_minus8
        out.push(RESERVED_5_BITS | BIT_DEPTH_MINUS_8); // bit_depth_chroma_minus8
        out.push(0); // numOfSequenceParameterSetExt
        Ok(())
    })
}

/// `colr`, part 12 clause 12.1.5: how to turn the samples back into colours.
fn color_information(out: &mut Vec<u8>) -> io::Result<()> {
    boxed(out, b"colr", |out| {
        out.extend_from_slice(COLOR_TYPE_NCLX);
        put_u16(out, u16::from(stream::COLOR_PRIMARIES));
        put_u16(out, u16::from(stream::TRANSFER_CHARACTERISTICS));
        put_u16(out, u16::from(stream::MATRIX_COEFFICIENTS));
        out.push(u8::from(stream::FULL_RANGE) << FULL_RANGE_SHIFT);
        Ok(())
    })
}

/// `stts`, part 12 clause 8.6.1.2: how long each sample is shown.
fn time_to_sample(out: &mut Vec<u8>, runs: &[(u32, u32)]) -> io::Result<()> {
    full_box(out, b"stts", 0, |out| {
        put_u32(out, count(runs)?);
        for &(sample_count, sample_delta) in runs {
            put_u32(out, sample_count);
            put_u32(out, sample_delta);
        }
        Ok(())
    })
}

/// `stss`, part 12 clause 8.6.2: the samples decoding can start at, numbered from one.
fn sync_samples(out: &mut Vec<u8>, samples: &[Sample]) -> io::Result<()> {
    full_box(out, b"stss", 0, |out| {
        let sync_count = samples.iter().filter(|sample| sample.is_sync).count();
        put_u32(
            out,
            u32::try_from(sync_count).map_err(|_| too_many_samples())?,
        );
        for (number, sample) in (FIRST_SAMPLE_NUMBER..).zip(samples) {
            if sample.is_sync {
                put_u32(out, number);
            }
        }
        Ok(())
    })
}

/// `stsc`, part 12 clause 8.7.4: one chunk holds every sample.
fn sample_to_chunk(out: &mut Vec<u8>, samples: &[Sample]) -> io::Result<()> {
    full_box(out, b"stsc", 0, |out| {
        put_u32(out, FIRST_AND_ONLY); // entry_count
        put_u32(out, FIRST_AND_ONLY); // first_chunk
        put_u32(out, count(samples)?); // samples_per_chunk
        put_u32(out, FIRST_AND_ONLY); // sample_description_index
        Ok(())
    })
}

/// `stsz`, part 12 clause 8.7.3.1: the size of each sample.
fn sample_sizes(out: &mut Vec<u8>, samples: &[Sample]) -> io::Result<()> {
    full_box(out, b"stsz", 0, |out| {
        put_u32(out, 0); // sample_size: the samples differ in size, so a table follows
        put_u32(out, count(samples)?);
        for sample in samples {
            put_u32(out, sample.size);
        }
        Ok(())
    })
}

/// `stco`, part 12 clause 8.7.5: where the one chunk starts.
///
/// Writes a placeholder for the offset and returns where it is.
fn chunk_offsets(out: &mut Vec<u8>) -> io::Result<usize> {
    let mut offset_at = 0;
    full_box(out, b"stco", 0, |out| {
        put_u32(out, FIRST_AND_ONLY); // entry_count
        offset_at = out.len();
        put_u32(out, 0);
        Ok(())
    })?;
    Ok(offset_at)
}

/// Appends a box of type `kind` whose content `fill` writes.
fn boxed(
    out: &mut Vec<u8>,
    kind: &[u8; 4],
    fill: impl FnOnce(&mut Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    let start = out.len();
    out.extend_from_slice(&[0; SIZE_FIELD]);
    out.extend_from_slice(kind);
    fill(out)?;

    let size = u32::try_from(out.len() - start)
        .map_err(|_| invalid("a box of the index outgrew its 32-bit size"))?;
    out.get_mut(start..start + SIZE_FIELD)
        .ok_or_else(|| invalid("a box lost its header"))?
        .copy_from_slice(&size.to_be_bytes());
    Ok(())
}

/// Appends a box that starts with a version and 24 bits of `flags` (part 12 clause 4.2).
///
/// The version is 0, which is the one whose times and offsets are 32 bits wide.
fn full_box(
    out: &mut Vec<u8>,
    kind: &[u8; 4],
    flags: u32,
    fill: impl FnOnce(&mut Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    boxed(out, kind, |out| {
        // The version is the first byte of this word, and the flags are the other three.
        put_u32(out, flags);
        fill(out)
    })
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

/// Returns the number of `items` as a table's 32-bit entry count.
fn count<T>(items: &[T]) -> io::Result<u32> {
    u32::try_from(items.len()).map_err(|_| too_many_samples())
}

fn too_many_samples() -> io::Error {
    invalid("the clip has more samples than a 32-bit count holds")
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "a failed test may panic")]

    use super::*;

    /// A High profile sequence parameter set, cut off after `level_idc`.
    const SPS: [u8; 4] = [0x67, 100, 0, 51];
    const PPS: [u8; 2] = [0x68, 0xEE];
    /// The bytes of three samples of two, three and one byte.
    const DATA: [u8; 6] = [1, 2, 3, 4, 5, 6];
    /// Where the tests cut [`DATA`] in two: in the middle of the second sample.
    const DATA_CUT: usize = 4;

    fn sample(millis: u64, size: u32, is_sync: bool) -> Sample {
        Sample {
            timestamp: Duration::from_millis(millis),
            size,
            is_sync,
        }
    }

    fn file(samples: &[Sample], end: Duration) -> io::Result<Vec<u8>> {
        let mut file = Vec::new();
        let (head, tail) = DATA.split_at(DATA_CUT);
        let track = Track {
            sps: &SPS,
            pps: &PPS,
            samples,
            data: &[head, tail],
            end,
        };
        write(&track, &mut file).map(|()| file)
    }

    /// Returns the type and the content of each box in `bytes`.
    fn boxes(mut bytes: &[u8]) -> Vec<([u8; 4], &[u8])> {
        let mut found = Vec::new();
        while let Some((header, rest)) = bytes.split_first_chunk::<8>() {
            let size = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
            let (content, next) = rest.split_at(size - header.len());
            found.push((header[4..].try_into().unwrap(), content));
            bytes = next;
        }
        found
    }

    /// Returns the content of the box at `path`, which names a box inside a box and so on.
    fn content<'a>(mut bytes: &'a [u8], path: &[&[u8; 4]]) -> &'a [u8] {
        for kind in path {
            bytes = boxes(bytes)
                .into_iter()
                .find(|(found, _)| found == *kind)
                .unwrap()
                .1;
        }
        bytes
    }

    /// Returns the 32-bit fields of the sample table `kind`, after its version and flags.
    fn table(file: &[u8], kind: &[u8; 4]) -> Vec<u32> {
        content(file, &[b"moov", b"trak", b"mdia", b"minf", b"stbl", kind])
            .as_chunks()
            .0
            .iter()
            .skip(1)
            .map(|&field| u32::from_be_bytes(field))
            .collect()
    }

    #[test]
    fn given_a_clip_when_written_then_the_index_comes_before_the_data() {
        let file = file(&[sample(0, 6, true)], Duration::from_millis(10)).unwrap();

        let kinds: Vec<[u8; 4]> = boxes(&file).into_iter().map(|(kind, _)| kind).collect();

        assert_eq!(kinds, [*b"ftyp", *b"moov", *b"mdat"]);
    }

    #[test]
    fn given_a_written_file_when_its_chunk_offset_is_followed_then_the_samples_are_there() {
        let samples = [
            sample(0, 2, true),
            sample(10, 3, false),
            sample(20, 1, false),
        ];
        let file = file(&samples, Duration::from_millis(30)).unwrap();

        let chunks = table(&file, b"stco");

        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0], 1);
        assert_eq!(file[chunks[1] as usize..], DATA);
        assert_eq!(table(&file, b"stsz"), [0, 3, 2, 3, 1]);
    }

    #[test]
    fn given_unevenly_spaced_samples_when_written_then_each_keeps_its_own_duration() {
        let samples = [
            sample(100, 2, true),
            sample(110, 3, false),
            sample(130, 1, false),
        ];
        let file = file(&samples, Duration::from_millis(140)).unwrap();

        // Three runs of one sample each: 10 ms, 20 ms and 10 ms at 90 ticks per millisecond.
        assert_eq!(table(&file, b"stts"), [3, 1, 900, 1, 1800, 1, 900]);
    }

    #[test]
    fn given_sixty_samples_a_second_when_written_then_one_run_holds_them_all() {
        // A sixtieth of a second is not a whole number of nanoseconds, so each timestamp is
        // a little early.
        let frame = |index: u32| Duration::from_secs(1) * index / 60;
        let samples = [0, 1, 2].map(|index| Sample {
            timestamp: frame(index),
            size: 2,
            is_sync: index == 0,
        });
        let file = file(&samples, frame(3)).unwrap();

        assert_eq!(table(&file, b"stts"), [1, 3, TIMESCALE / 60]);
    }

    #[test]
    fn given_sync_samples_when_written_then_the_sync_table_numbers_them_from_one() {
        let samples = [
            sample(0, 2, true),
            sample(10, 3, false),
            sample(20, 1, true),
        ];
        let file = file(&samples, Duration::from_millis(30)).unwrap();

        assert_eq!(table(&file, b"stss"), [2, 1, 3]);
    }

    #[test]
    fn given_parameter_sets_when_written_then_the_decoder_configuration_carries_them() {
        let file = file(&[sample(0, 6, true)], Duration::from_millis(10)).unwrap();
        let record_at = file.windows(4).position(|kind| kind == b"avcC").unwrap() + 4;

        let expected = [
            &[CONFIGURATION_VERSION, 100, 0, 51, 0xFF, 0xE1, 0, 4][..],
            &SPS,
            &[1, 0, 2],
            &PPS,
            &[0xFD, 0xF8, 0xF8, 0],
        ]
        .concat();
        assert_eq!(file[record_at..record_at + expected.len()], expected);
    }

    #[test]
    fn given_a_timestamp_that_goes_back_when_written_then_the_clip_is_refused() {
        let samples = [
            sample(0, 2, true),
            sample(20, 3, false),
            sample(10, 1, false),
        ];

        assert!(file(&samples, Duration::from_millis(30)).is_err());
    }

    #[test]
    fn given_sizes_that_do_not_add_up_to_the_data_when_written_then_the_clip_is_refused() {
        assert!(file(&[sample(0, 5, true)], Duration::from_millis(10)).is_err());
    }

    #[test]
    fn given_more_samples_than_a_32_bit_box_holds_when_its_header_is_built_then_it_is_refused() {
        let largest = media_data_header(MAX_SAMPLE_BYTES).unwrap();

        assert_eq!(largest, [0xFF, 0xFF, 0xFF, 0xFF, b'm', b'd', b'a', b't']);
        assert!(media_data_header(MAX_SAMPLE_BYTES + 1).is_err());
    }
}
