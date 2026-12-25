// SPDX-License-Identifier: MIT

//! H.264 byte streams: finding the NAL units in one and repacking them for an MP4 file.
//!
//! The encoder writes the byte stream format of Rec. ITU-T H.264 annex B, in which a start code
//! precedes each NAL unit. An MP4 file stores each NAL unit behind its length instead
//! (ISO/IEC 14496-15:2017, clause 5.3.2). Clause and table numbers below refer to H.264 unless
//! they name another document.

#![forbid(unsafe_code)]

/// `start_code_prefix_one_3bytes` (clause B.1.1). Zero bytes before it belong to no NAL unit.
const START_CODE: [u8; 3] = [0, 0, 1];

/// The bits of a NAL unit's first byte that hold `nal_unit_type` (clause 7.3.1).
const NAL_UNIT_TYPE_MASK: u8 = 0b0001_1111;
/// `nal_unit_type` of a sequence parameter set (table 7-1).
const NAL_UNIT_TYPE_SPS: u8 = 7;
/// `nal_unit_type` of a picture parameter set (table 7-1).
const NAL_UNIT_TYPE_PPS: u8 = 8;

/// Bytes in the length that precedes each NAL unit of an MP4 sample.
///
/// The file states it as `lengthSizeMinusOne` (ISO/IEC 14496-15:2017, clause 5.3.3.1.2). Four
/// bytes is the size every player handles and the only one that holds any NAL unit.
pub(crate) const LENGTH_SIZE: usize = 4;

/// Returns where the first start code of `bytes` begins.
fn find_start_code(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(START_CODE.len())
        .position(|window| window == START_CODE)
}

/// The NAL units of an annex B byte stream, each without its start code.
pub(crate) struct NalUnits<'a> {
    /// What follows the start code of the next NAL unit. Empty once the stream is used up.
    rest: &'a [u8],
}

impl<'a> NalUnits<'a> {
    /// Returns the NAL units of `stream`. Bytes before its first start code are not one.
    pub(crate) fn new(stream: &'a [u8]) -> Self {
        let rest = find_start_code(stream)
            .and_then(|start| stream.get(start + START_CODE.len()..))
            .unwrap_or_default();
        Self { rest }
    }
}

impl<'a> Iterator for NalUnits<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        while !self.rest.is_empty() {
            let (unit, rest) = match find_start_code(self.rest) {
                Some(start) => {
                    let (unit, next) = self.rest.split_at(start);
                    (unit, next.get(START_CODE.len()..).unwrap_or_default())
                }
                None => (self.rest, <&[u8]>::default()),
            };
            self.rest = rest;

            // A NAL unit ends in a non-zero byte (clause 7.4.1), so zero bytes at its end are the
            // `trailing_zero_8bits` of the byte stream, or the extra zero of a four-byte start
            // code (clause B.1.2).
            let unit = without_trailing_zeros(unit);
            if !unit.is_empty() {
                return Some(unit);
            }
        }
        None
    }
}

/// Returns `bytes` up to and including its last non-zero byte.
fn without_trailing_zeros(bytes: &[u8]) -> &[u8] {
    let length = bytes
        .iter()
        .rposition(|&byte| byte != 0)
        .map_or(0, |last| last + 1);
    bytes.get(..length).unwrap_or_default()
}

/// Returns how many bytes the NAL units of the annex B `stream` take when each stands behind its
/// length, which is none for a stream without a NAL unit. It is what
/// [`write_length_prefixed`] writes.
pub(crate) fn length_prefixed_len(stream: &[u8]) -> usize {
    NalUnits::new(stream)
        .map(|unit| LENGTH_SIZE + unit.len())
        .sum()
}

/// Copies the NAL units of the annex B `stream` to the start of `out`, each behind its length.
///
/// Returns how many bytes were written, which is none for a stream without a NAL unit, or
/// `None` if `out` is too small for all of them. Never allocates.
pub(crate) fn write_length_prefixed(stream: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut written = 0;
    for unit in NalUnits::new(stream) {
        let length = u32::try_from(unit.len()).ok()?;
        let end = written + LENGTH_SIZE + unit.len();
        let (prefix, payload) = out.get_mut(written..end)?.split_at_mut(LENGTH_SIZE);
        prefix.copy_from_slice(&length.to_be_bytes());
        payload.copy_from_slice(unit);
        written = end;
    }
    Some(written)
}

/// The parameter sets a decoder needs before the first picture, each as one NAL unit.
pub(crate) struct ParameterSets<'a> {
    /// The sequence parameter set.
    pub(crate) sps: &'a [u8],
    /// The picture parameter set.
    pub(crate) pps: &'a [u8],
}

impl<'a> ParameterSets<'a> {
    /// Finds the two parameter sets in an annex B `stream`, or returns `None` if one is missing.
    pub(crate) fn find(stream: &'a [u8]) -> Option<Self> {
        let of_type = |wanted| {
            NalUnits::new(stream)
                .find(|unit| unit.first().map(|header| header & NAL_UNIT_TYPE_MASK) == Some(wanted))
        };
        Some(Self {
            sps: of_type(NAL_UNIT_TYPE_SPS)?,
            pps: of_type(NAL_UNIT_TYPE_PPS)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_three_and_four_byte_start_codes_when_split_then_each_nal_unit_is_found() {
        let stream = [
            0, 0, 0, 1, 0x67, 0xAA, 0, 0, 1, 0x68, 0xBB, 0, 0, 0, 1, 0x65, 0xCC,
        ];

        let units: Vec<&[u8]> = NalUnits::new(&stream).collect();

        assert_eq!(units, [&[0x67, 0xAA][..], &[0x68, 0xBB], &[0x65, 0xCC]]);
    }

    #[test]
    fn given_zero_bytes_after_the_last_nal_unit_when_split_then_they_are_left_out() {
        let stream = [0, 0, 1, 0x65, 0x80, 0, 0, 0];

        let units: Vec<&[u8]> = NalUnits::new(&stream).collect();

        assert_eq!(units, [&[0x65, 0x80][..]]);
    }

    #[test]
    fn given_a_byte_stream_when_repacked_then_each_nal_unit_follows_its_length() {
        let stream = [0, 0, 0, 1, 0x65, 0x11, 0x22, 0, 0, 1, 0x41];
        let mut out = [0xFF; 16];

        let written = write_length_prefixed(&stream, &mut out);

        assert_eq!(written, Some(12));
        assert_eq!(out[..12], [0, 0, 0, 3, 0x65, 0x11, 0x22, 0, 0, 0, 1, 0x41]);
    }

    #[test]
    fn given_a_byte_stream_when_its_stored_size_is_asked_then_it_is_what_repacking_writes() {
        let stream = [0, 0, 0, 1, 0x65, 0x11, 0x22, 0, 0, 1, 0x41, 0, 0];
        let mut out = [0; 16];

        let size = length_prefixed_len(&stream);

        assert_eq!(Some(size), write_length_prefixed(&stream, &mut out));
        assert_eq!(length_prefixed_len(&[0x65, 0x11]), 0);
    }

    #[test]
    fn given_too_little_room_when_repacked_then_no_length_is_reported() {
        let stream = [0, 0, 1, 0x65, 0x11, 0x22];
        let mut out = [0; LENGTH_SIZE + 2];

        assert_eq!(write_length_prefixed(&stream, &mut out), None);
    }

    #[test]
    fn given_a_stream_with_both_parameter_sets_when_searched_then_each_is_found_by_its_type() {
        let stream = [0, 0, 0, 1, 0x68, 0xBB, 0, 0, 0, 1, 0x67, 0x64, 0, 0x33];

        let sets = ParameterSets::find(&stream);

        assert_eq!(
            sets.as_ref().map(|sets| sets.sps),
            Some(&[0x67, 0x64, 0, 0x33][..])
        );
        assert_eq!(sets.as_ref().map(|sets| sets.pps), Some(&[0x68, 0xBB][..]));
    }

    #[test]
    fn given_a_stream_without_a_picture_parameter_set_when_searched_then_nothing_is_returned() {
        let stream = [0, 0, 0, 1, 0x67, 0x64, 0, 0x33];

        assert!(ParameterSets::find(&stream).is_none());
    }
}
