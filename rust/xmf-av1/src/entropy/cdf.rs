//! Probabilities of the symbols, and how they adapt.

use bytemuck::cast;
use wide::{i16x8, u16x8, CmpEq, CmpLt};

use super::default_cdfs;

/// Probabilities of a symbol with up to `LEN` values.
///
/// The element `i` is the probability that the symbol is larger than `i`, in 1/32768. This is the inverse of what the
/// specification stores. The last element counts the symbols coded, up to 32. When there are fewer values than `LEN`,
/// the elements between them and the count are 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Cdf<const LEN: usize>(pub(super) [u16; LEN]);

impl<const LEN: usize> Cdf<LEN> {
    /// Makes probabilities from the cumulative ones of the specification, without the last one, which is 32768.
    pub(super) const fn new<const COUNT: usize>(cumulative: [u16; COUNT]) -> Self {
        assert!(COUNT < LEN, "the count needs an element");
        let mut values = [0; LEN];
        let mut index = 0;
        while index < COUNT {
            values[index] = (1 << 15) - cumulative[index];
            index += 1;
        }
        Self(values)
    }

    /// Makes probabilities for a symbol with two values. `probability` is the one of the second value, in 1/32768.
    pub fn from_probability(probability: u16) -> Self {
        let mut values = [0; LEN];
        values[0] = probability;
        Self(values)
    }

    /// Returns the probability of a value, in 1/32768.
    pub fn probability(&self, symbol: usize) -> u16 {
        // The last element is the count, and nothing is larger than the last value.
        let larger_than = |symbol: usize| if symbol < LEN - 1 { self.0[symbol] } else { 0 };
        let from = if symbol == 0 { 1 << 15 } else { larger_than(symbol - 1) };
        from - larger_than(symbol)
    }

    /// Makes `symbol` more likely.
    #[inline(always)]
    pub(super) fn adapt(&mut self, symbol: usize, symbol_count: usize) {
        let count = self.0[LEN - 1];
        let rate = 3 + u32::from(count > 15) + u32::from(count > 31) + symbol_count.ilog2().min(2);
        let next_count = count + u16::from(count < 32);
        if LEN == 2 {
            let value = self.0[0];
            self.0[0] = if symbol > 0 {
                value + (((1 << 15) - value) >> rate)
            } else {
                value - (value >> rate)
            };
            self.0[1] = next_count;
            return;
        }
        // Both values in vectors, then a choice without a branch. The count is in one of them.
        for (part, values) in self.0.chunks_mut(8).enumerate() {
            let mut lanes = [0; 8];
            lanes[..values.len()].copy_from_slice(values);
            let old = u16x8::new(lanes);
            let up = old + ((u16x8::splat(1 << 15) - old) >> rate);
            let down = old - (old >> rate);
            let indices = i16x8::new([0, 1, 2, 3, 4, 5, 6, 7]) + i16x8::splat(8 * part as i16);
            let is_up: u16x8 = cast(indices.cmp_lt(i16x8::splat(symbol as i16)));
            let is_count: u16x8 = cast(indices.cmp_eq(i16x8::splat(LEN as i16 - 1)));
            let new = (up & is_up) | (down & (is_up ^ u16x8::splat(u16::MAX)));
            let new = (new & (is_count ^ u16x8::splat(u16::MAX))) | (u16x8::splat(next_count) & is_count);
            values.copy_from_slice(&new.to_array()[..values.len()]);
        }
    }
}

/// One or several [`Cdf`]s.
trait CdfSet {
    /// Forgets how many symbols were coded, so that the probabilities adapt faster again.
    fn reset_counts(&mut self);
}

impl<const LEN: usize> CdfSet for Cdf<LEN> {
    fn reset_counts(&mut self) {
        self.0[LEN - 1] = 0;
    }
}

impl<T: CdfSet, const COUNT: usize> CdfSet for [T; COUNT] {
    fn reset_counts(&mut self) {
        self.iter_mut().for_each(T::reset_counts);
    }
}

macro_rules! cdf_sets {
    ($($(#[$doc:meta])* pub struct $name:ident { $($(#[$field_doc:meta])* pub $field:ident: $type:ty,)* })*) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct $name {
            $($(#[$field_doc])* pub $field: $type,)*
        }

        impl CdfSet for $name {
            fn reset_counts(&mut self) {
                $(self.$field.reset_counts();)*
            }
        }
    )*};
}

cdf_sets! {
    /// Probabilities of everything but the coefficients. The indices are the contexts.
    pub struct ModeCdfs {
        /// Context above, then on the left.
        pub intra_frame_y_mode: [[Cdf<16>; 5]; 5],
        pub y_mode: [Cdf<16>; 4],
        /// Whether chroma from luma is allowed, then the luma mode.
        pub uv_mode: [[Cdf<16>; 13]; 2],
        pub angle_delta: [Cdf<8>; 8],
        pub use_intra_block_copy: Cdf<2>,
        pub partition_8: [Cdf<4>; 4],
        /// Blocks of 16, 32 and 64.
        pub partition: [[Cdf<16>; 4]; 3],
        pub partition_128: [Cdf<8>; 4],
        pub segment_id: [Cdf<8>; 3],
        pub is_segment_id_predicted: [Cdf<2>; 3],
        /// Largest sizes of 8, 16, 32 and 64.
        pub tx_depth: [[Cdf<4>; 3]; 4],
        pub splits_tx: [Cdf<2>; 21],
        pub filter_intra_mode: Cdf<8>,
        pub use_filter_intra: [Cdf<2>; 22],
        pub interp_filter: [Cdf<4>; 16],
        pub motion_mode: [Cdf<4>; 22],
        pub new_mv: [Cdf<2>; 6],
        pub zero_mv: [Cdf<2>; 2],
        pub ref_mv: [Cdf<2>; 6],
        pub drl_mode: [Cdf<2>; 3],
        pub compound_mode: [Cdf<8>; 8],
        pub is_inter: [Cdf<2>; 4],
        pub is_compound: [Cdf<2>; 5],
        pub skip_mode: [Cdf<2>; 3],
        pub skip: [Cdf<2>; 3],
        /// Context, then the bit.
        pub comp_ref: [[Cdf<2>; 3]; 3],
        pub comp_bwd_ref: [[Cdf<2>; 2]; 3],
        pub single_ref: [[Cdf<2>; 6]; 3],
        /// Inter prediction, then intra block copy.
        pub mv: [MvCdfs; 2],
        pub has_palette_y: [[Cdf<2>; 3]; 7],
        pub has_palette_uv: [Cdf<2>; 2],
        /// Luma, then chroma.
        pub palette_size: [[Cdf<8>; 7]; 2],
        /// Luma then chroma, size of the palette from 2, context.
        pub palette_colour: [[[Cdf<8>; 5]; 7]; 2],
        pub delta_q: Cdf<4>,
        pub delta_lf: Cdf<4>,
        pub delta_lf_multi: [Cdf<4>; 4],
        /// `Tx_Size_Sqr` from 0 for 4 samples, then the intra mode.
        pub intra_tx_set1: [[Cdf<8>; 13]; 2],
        pub intra_tx_set2: [[Cdf<8>; 13]; 3],
        pub inter_tx_set1: [Cdf<16>; 2],
        pub inter_tx_set2: Cdf<16>,
        pub inter_tx_set3: [Cdf<2>; 4],
        pub use_obmc: [Cdf<2>; 22],
        pub inter_intra: [Cdf<2>; 3],
        pub inter_intra_mode: [Cdf<4>; 3],
        pub wedge_index: [Cdf<16>; 22],
        pub wedge_inter_intra: [Cdf<2>; 22],
        pub comp_group_idx: [Cdf<2>; 6],
        pub compound_idx: [Cdf<2>; 6],
        pub compound_type: [Cdf<2>; 22],
        pub comp_ref_type: [Cdf<2>; 5],
        pub uni_comp_ref: [[Cdf<2>; 3]; 3],
        pub cfl_sign: Cdf<8>,
        pub cfl_alpha: [Cdf<16>; 6],
        pub use_wiener: Cdf<2>,
        pub use_self_guided: Cdf<2>,
        pub restoration_type: Cdf<4>,
    }

    pub struct MvCdfs {
        pub joint: Cdf<4>,
        /// Vertical, then horizontal.
        pub components: [MvComponentCdfs; 2],
    }

    pub struct MvComponentCdfs {
        pub sign: Cdf<2>,
        pub class: Cdf<16>,
        pub class0_bit: Cdf<2>,
        pub class0_fraction: [Cdf<4>; 2],
        pub class0_high_precision: Cdf<2>,
        pub bits: [Cdf<2>; 10],
        pub fraction: Cdf<4>,
        pub high_precision: Cdf<2>,
    }

    /// Probabilities of the coefficients.
    pub struct CoefCdfs {
        /// Size of the transform, then the context.
        pub all_zero: [[Cdf<2>; 13]; 5],
        /// Number of coefficients from 16 to 1024, plane type, and whether the transform has two dimensions.
        pub eob_point: [[[Cdf<16>; 2]; 2]; 7],
        /// Size of the transform, plane type, context.
        pub eob_extra: [[[Cdf<2>; 9]; 2]; 5],
        pub dc_sign: [[Cdf<2>; 3]; 2],
        pub base_eob: [[[Cdf<4>; 4]; 2]; 5],
        pub base: [[[Cdf<4>; 42]; 2]; 5],
        pub range: [[[Cdf<4>; 21]; 2]; 5],
    }
}

/// All the probabilities of a tile, or the ones that a frame leaves for the next ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cdfs {
    pub modes: ModeCdfs,
    pub coefs: CoefCdfs,
}

impl Cdfs {
    /// Returns the probabilities at the start of a stream. The ones of the coefficients depend on the quantizer.
    pub fn new(quantizer_index: u8) -> Self {
        let set = match quantizer_index {
            0..=20 => 0,
            21..=60 => 1,
            61..=120 => 2,
            _ => 3,
        };
        Self {
            modes: default_cdfs::MODES.clone(),
            coefs: default_cdfs::COEFS[set].clone(),
        }
    }

    /// Forgets how many symbols were coded, as `load_cdfs()` does.
    pub fn reset_counts(&mut self) {
        self.modes.reset_counts();
        self.coefs.reset_counts();
    }
}
