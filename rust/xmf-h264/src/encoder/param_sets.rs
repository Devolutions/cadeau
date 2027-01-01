//! Sequence and picture parameter sets.

use super::bits::BitWriter;
use super::config::{Params, Profile};

/// Number of bits of the frame number in the slice headers.
pub(super) const FRAME_NUMBER_BITS: u32 = 15;

/// Writes the payload of the sequence parameter set.
pub(super) fn write_sps(params: &Params, bits: &mut BitWriter) {
    let profile = params.profile;
    bits.write(
        8,
        match profile {
            Profile::Baseline => 66,
            Profile::Main => 77,
            Profile::High => 100,
        },
    );
    bits.flag(profile == Profile::Baseline);
    bits.flag(profile != Profile::High);
    bits.flag(false);
    bits.flag(params.level_1b);
    if profile == Profile::High {
        // The constraints of the Constrained High profile: no fields and no B slices.
        bits.write(4, 0b1100);
    } else {
        bits.write(4, 0);
    }
    bits.write(8, u32::from(params.level_idc));
    bits.ue(0); // Identifier.
    if profile == Profile::High {
        bits.ue(1); // 4:2:0.
        bits.ue(0); // 8 bits of luma.
        bits.ue(0); // 8 bits of chroma.
        bits.flag(false);
        bits.flag(false); // No scaling matrix.
    }
    bits.ue(FRAME_NUMBER_BITS - 4);
    bits.ue(2); // The frames are shown in the order of the stream.
    bits.ue(params.reference_count as u32);
    bits.flag(params.has_gaps); // Gaps in the frame numbers.
    bits.ue(params.mb_width as u32 - 1);
    bits.ue(params.mb_height as u32 - 1);
    bits.flag(true); // Only frames, no fields.
    bits.flag(params.level_idc >= 30); // Direct 8x8 inference.

    let right = params.mb_width * 16 - params.actual_width;
    let bottom = params.mb_height * 16 - params.actual_height;
    let cropped = right > 0 || bottom > 0;
    bits.flag(cropped);
    if cropped {
        bits.ue(0);
        bits.ue(right as u32 / 2);
        bits.ue(0);
        bits.ue(bottom as u32 / 2);
    }
    bits.flag(true);
    write_vui(params, bits);
    bits.trailing_bits();
}

/// Writes the usability information, which tells the player how to show the frames.
fn write_vui(params: &Params, bits: &mut BitWriter) {
    bits.flag(false); // Aspect ratio.
    bits.flag(false); // Overscan.
    bits.flag(params.color.is_some());
    if let Some(color) = params.color {
        bits.write(3, 5); // Unspecified video format.
        bits.flag(color.full_range);
        bits.flag(true);
        bits.write(8, u32::from(color.primaries));
        bits.write(8, u32::from(color.transfer));
        bits.write(8, u32::from(color.matrix));
    }
    bits.flag(false); // Chroma location.
    bits.flag(false); // Timing.
    bits.flag(false); // NAL decoder parameters.
    bits.flag(false); // VCL decoder parameters.
    bits.flag(false); // Picture structure.
    bits.flag(true); // Restrictions, so that the decoder shows each frame at once.
    bits.flag(true);
    bits.ue(0);
    bits.ue(0);
    bits.ue(16);
    bits.ue(16);
    bits.ue(0); // No reordering.
    bits.ue(params.reference_count as u32);
}

/// Writes the payload of the message that a decoder can start here, and has the whole picture `frames` frames later.
pub(super) fn write_recovery_point(frames: u32, bits: &mut BitWriter) {
    let mut message = BitWriter::default();
    message.ue(frames);
    message.flag(true); // The pictures after this are the same as without the start.
    message.flag(false); // No broken link.
    message.write(2, 0); // The slice groups do not change.
    if message.position() % 8 != 0 {
        message.write(1, 1);
    }
    message.flush();
    bits.write(8, 6); // Recovery point.
    bits.write(8, message.as_bytes().len() as u32);
    bits.bytes(message.as_bytes());
    bits.trailing_bits();
}

/// Writes the payload of the picture parameter set.
pub(super) fn write_pps(params: &Params, bits: &mut BitWriter) {
    bits.ue(0); // Identifier.
    bits.ue(0); // Identifier of the sequence parameter set.
    bits.flag(params.cabac);
    bits.flag(false); // Picture order in the slices.
    bits.ue(0); // One slice group.
    bits.ue(0); // One reference in list 0.
    bits.ue(0); // One reference in list 1.
    bits.flag(false); // Weighted prediction.
    bits.write(2, 0);
    bits.se(0); // Initial quantizer of 26.
    bits.se(0);
    bits.se(0); // Offset of the chroma quantizer.
    bits.flag(true); // The slices control the deblocking filter.
    bits.flag(false); // Constrained intra prediction.
    bits.flag(false); // Redundant pictures.
    bits.trailing_bits();
}
