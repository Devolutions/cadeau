//! Coding of the parameters of a frame.

use super::nlsf::{NlsfCodebook, NlsfIndices, MAX_AMPLITUDE, SYMBOLS, VECTORS};
use super::tables::{
    DELTA_GAIN_ICDF, GAIN_ICDF, LTP_CODEBOOKS, LTP_PER_INDEX_ICDF, LTP_SCALE_ICDF, NLSF_CB_NB_MB, NLSF_CB_WB,
    NLSF_EXT_ICDF, NLSF_INTERPOLATION_FACTOR_ICDF, PITCH_CONTOUR_10_MS_ICDF, PITCH_CONTOUR_10_MS_NB_ICDF,
    PITCH_CONTOUR_ICDF, PITCH_CONTOUR_NB_ICDF, PITCH_DELTA_ICDF, PITCH_LAG_ICDF, TYPE_OFFSET_NO_VAD_ICDF,
    TYPE_OFFSET_VAD_ICDF, UNIFORM4_ICDF, UNIFORM6_ICDF, UNIFORM8_ICDF,
};
use super::{Conditional, SignalType, MAX_LPC_ORDER, MAX_SUBFRAMES};
use crate::range::{RangeDecoder, RangeEncoder};

/// The parameters of a frame, as they are in the packet.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SideInfo {
    pub(super) gains: [i8; MAX_SUBFRAMES],
    pub(super) ltp: [i8; MAX_SUBFRAMES],
    pub(super) nlsf: NlsfIndices,
    pub(super) lag: i16,
    pub(super) contour: i8,
    pub(super) signal_type: SignalType,
    /// Whether the quantization offset is the larger one.
    pub(super) high_offset: bool,
    pub(super) nlsf_interpolation_q2: i8,
    pub(super) ltp_periodicity: i8,
    pub(super) ltp_scale: i8,
    pub(super) seed: i8,
}

/// What the coding of the pitch lag of a frame needs from the previous frame.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PreviousPitch {
    pub(super) signal_type: SignalType,
    pub(super) lag: i16,
}

/// The codebook for an internal sampling rate.
pub(super) fn nlsf_codebook(rate_khz: usize) -> &'static NlsfCodebook {
    if rate_khz == 16 {
        &NLSF_CB_WB
    } else {
        &NLSF_CB_NB_MB
    }
}

fn lag_low_bits_icdf(rate_khz: usize) -> &'static [u8] {
    match rate_khz {
        16 => &UNIFORM8_ICDF,
        12 => &UNIFORM6_ICDF,
        _ => &UNIFORM4_ICDF,
    }
}

fn contour_icdf(rate_khz: usize, subframes: usize) -> &'static [u8] {
    match (rate_khz, subframes) {
        (8, MAX_SUBFRAMES) => &PITCH_CONTOUR_NB_ICDF,
        (8, _) => &PITCH_CONTOUR_10_MS_NB_ICDF,
        (_, MAX_SUBFRAMES) => &PITCH_CONTOUR_ICDF,
        _ => &PITCH_CONTOUR_10_MS_ICDF,
    }
}

impl SideInfo {
    /// Reads the parameters. The ones that the packet does not have keep their value.
    pub(super) fn decode(
        &mut self,
        range: &mut RangeDecoder<'_>,
        previous: &mut PreviousPitch,
        rate_khz: usize,
        subframes: usize,
        active: bool,
        conditional: Conditional,
    ) {
        let type_offset = if active {
            range.icdf(&TYPE_OFFSET_VAD_ICDF, 8) + 2
        } else {
            range.icdf(&TYPE_OFFSET_NO_VAD_ICDF, 8)
        };
        self.signal_type = match type_offset >> 1 {
            0 => SignalType::Inactive,
            1 => SignalType::Unvoiced,
            _ => SignalType::Voiced,
        };
        self.high_offset = type_offset & 1 != 0;

        let (first_gain, other_gains) = self.gains[..subframes].split_at_mut(1);
        first_gain[0] = if conditional == Conditional::Dependent {
            range.icdf(&DELTA_GAIN_ICDF, 8) as i8
        } else {
            let high = range.icdf(&GAIN_ICDF[self.signal_type as usize], 8);
            (high << 3 | range.icdf(&UNIFORM8_ICDF, 8)) as i8
        };
        for gain in other_gains {
            *gain = range.icdf(&DELTA_GAIN_ICDF, 8) as i8;
        }

        let codebook = nlsf_codebook(rate_khz);
        let vector = range.icdf(&codebook.cb1_icdf[(self.signal_type as usize >> 1) * VECTORS..], 8);
        self.nlsf[0] = vector as i8;
        let (tables, _) = codebook.unpack(vector);
        for (index, &table) in self.nlsf[1..].iter_mut().zip(&tables[..codebook.order]) {
            let mut value = range.icdf(&codebook.ec_icdf[table..], 8) as i32;
            if value == 0 {
                value -= range.icdf(&NLSF_EXT_ICDF, 8) as i32;
            } else if value == 2 * MAX_AMPLITUDE {
                value += range.icdf(&NLSF_EXT_ICDF, 8) as i32;
            }
            *index = (value - MAX_AMPLITUDE) as i8;
        }

        self.nlsf_interpolation_q2 = if subframes == MAX_SUBFRAMES {
            range.icdf(&NLSF_INTERPOLATION_FACTOR_ICDF, 8) as i8
        } else {
            4
        };

        if self.signal_type == SignalType::Voiced {
            self.decode_pitch(range, previous, rate_khz, subframes, conditional);
        }
        previous.signal_type = self.signal_type;
        self.seed = range.icdf(&UNIFORM4_ICDF, 8) as i8;
    }

    fn decode_pitch(
        &mut self,
        range: &mut RangeDecoder<'_>,
        previous: &mut PreviousPitch,
        rate_khz: usize,
        subframes: usize,
        conditional: Conditional,
    ) {
        let delta = if conditional == Conditional::Dependent && previous.signal_type == SignalType::Voiced {
            range.icdf(&PITCH_DELTA_ICDF, 8) as i16
        } else {
            0
        };
        self.lag = if delta > 0 {
            previous.lag.wrapping_add(delta - 9)
        } else {
            let high = range.icdf(&PITCH_LAG_ICDF, 8) * (rate_khz >> 1);
            (high + range.icdf(lag_low_bits_icdf(rate_khz), 8)) as i16
        };
        previous.lag = self.lag;
        self.contour = range.icdf(contour_icdf(rate_khz, subframes), 8) as i8;

        self.ltp_periodicity = range.icdf(&LTP_PER_INDEX_ICDF, 8) as i8;
        let codebook = &LTP_CODEBOOKS[self.ltp_periodicity as usize];
        for index in &mut self.ltp[..subframes] {
            *index = range.icdf(codebook.gain_icdf, 8) as i8;
        }
        self.ltp_scale = if conditional == Conditional::Independent {
            range.icdf(&LTP_SCALE_ICDF, 8) as i8
        } else {
            0
        };
    }

    /// Writes the parameters. The packet says elsewhere whether the frame is active.
    pub(super) fn encode(
        &self,
        range: &mut RangeEncoder,
        previous: &mut PreviousPitch,
        rate_khz: usize,
        subframes: usize,
        conditional: Conditional,
    ) {
        let type_offset = 2 * self.signal_type as usize + usize::from(self.high_offset);
        if type_offset >= 2 {
            range.icdf(type_offset - 2, &TYPE_OFFSET_VAD_ICDF, 8);
        } else {
            range.icdf(type_offset, &TYPE_OFFSET_NO_VAD_ICDF, 8);
        }

        let first_gain = self.gains[0] as usize;
        if conditional == Conditional::Dependent {
            range.icdf(first_gain, &DELTA_GAIN_ICDF, 8);
        } else {
            range.icdf(first_gain >> 3, &GAIN_ICDF[self.signal_type as usize], 8);
            range.icdf(first_gain & 7, &UNIFORM8_ICDF, 8);
        }
        for &gain in &self.gains[1..subframes] {
            range.icdf(gain as usize, &DELTA_GAIN_ICDF, 8);
        }

        let codebook = nlsf_codebook(rate_khz);
        let vector = self.nlsf[0] as usize;
        range.icdf(
            vector,
            &codebook.cb1_icdf[(self.signal_type as usize >> 1) * VECTORS..],
            8,
        );
        let (tables, _) = codebook.unpack(vector);
        for (&index, &table) in self.nlsf[1..].iter().zip(&tables[..codebook.order]) {
            let index = i32::from(index);
            let symbol = index.clamp(-MAX_AMPLITUDE, MAX_AMPLITUDE);
            range.icdf((symbol + MAX_AMPLITUDE) as usize, &codebook.ec_icdf[table..], 8);
            if symbol.abs() == MAX_AMPLITUDE {
                range.icdf((index.abs() - MAX_AMPLITUDE) as usize, &NLSF_EXT_ICDF, 8);
            }
        }
        if subframes == MAX_SUBFRAMES {
            range.icdf(self.nlsf_interpolation_q2 as usize, &NLSF_INTERPOLATION_FACTOR_ICDF, 8);
        }

        if self.signal_type == SignalType::Voiced {
            self.encode_pitch(range, previous, rate_khz, subframes, conditional);
        }
        previous.signal_type = self.signal_type;
        range.icdf(self.seed as usize, &UNIFORM4_ICDF, 8);
    }

    fn encode_pitch(
        &self,
        range: &mut RangeEncoder,
        previous: &mut PreviousPitch,
        rate_khz: usize,
        subframes: usize,
        conditional: Conditional,
    ) {
        let mut absolute = true;
        if conditional == Conditional::Dependent && previous.signal_type == SignalType::Voiced {
            let delta = self.lag - previous.lag;
            absolute = !(-8..=11).contains(&delta);
            let symbol = if absolute { 0 } else { delta + 9 };
            range.icdf(symbol as usize, &PITCH_DELTA_ICDF, 8);
        }
        if absolute {
            let step = rate_khz >> 1;
            range.icdf(self.lag as usize / step, &PITCH_LAG_ICDF, 8);
            range.icdf(self.lag as usize % step, lag_low_bits_icdf(rate_khz), 8);
        }
        previous.lag = self.lag;
        range.icdf(self.contour as usize, contour_icdf(rate_khz, subframes), 8);

        range.icdf(self.ltp_periodicity as usize, &LTP_PER_INDEX_ICDF, 8);
        let codebook = &LTP_CODEBOOKS[self.ltp_periodicity as usize];
        for &index in &self.ltp[..subframes] {
            range.icdf(index as usize, codebook.gain_icdf, 8);
        }
        if conditional == Conditional::Independent {
            range.icdf(self.ltp_scale as usize, &LTP_SCALE_ICDF, 8);
        }
    }
}

const _: () = assert!(SYMBOLS == 9 && MAX_LPC_ORDER == 16);
