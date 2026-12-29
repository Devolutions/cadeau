//! Bit costs, in units of 1/512 bit, and the prefix trees they are computed from.

use crate::codec::tables::{
    INTERP_FILTER_TREE, INTER_MODE_TREE, INTRA_MODE_TREE, MV_CLASS_TREE, MV_FR_TREE, MV_JOINT_TREE, PARTITION_TREE,
};

use super::boolcoder::BoolEncoder;

/// Costs are scaled by `1 << PROB_COST_SHIFT`.
pub const PROB_COST_SHIFT: u32 = 9;

/// `-log2(p / 256)` for every probability `p`.
#[rustfmt::skip]
static PROB_COST: [u16; 256] = [
    4096, 4096, 3584, 3284, 3072, 2907, 2772, 2659, 2560, 2473, 2395, 2325, 2260, 2201, 2147, 2096,
    2048, 2003, 1961, 1921, 1883, 1847, 1813, 1780, 1748, 1718, 1689, 1661, 1635, 1609, 1584, 1559,
    1536, 1513, 1491, 1470, 1449, 1429, 1409, 1390, 1371, 1353, 1335, 1318, 1301, 1284, 1268, 1252,
    1236, 1221, 1206, 1192, 1177, 1163, 1149, 1136, 1123, 1110, 1097, 1084, 1072, 1059, 1047, 1036,
    1024, 1013, 1001, 990, 979, 968, 958, 947, 937, 927, 917, 907, 897, 887, 878, 868,
    859, 850, 841, 832, 823, 814, 806, 797, 789, 780, 772, 764, 756, 748, 740, 732,
    724, 717, 709, 702, 694, 687, 680, 673, 665, 658, 651, 644, 637, 631, 624, 617,
    611, 604, 598, 591, 585, 578, 572, 566, 560, 554, 547, 541, 535, 530, 524, 518,
    512, 506, 501, 495, 489, 484, 478, 473, 467, 462, 456, 451, 446, 441, 435, 430,
    425, 420, 415, 410, 405, 400, 395, 390, 385, 380, 375, 371, 366, 361, 356, 352,
    347, 343, 338, 333, 329, 324, 320, 316, 311, 307, 302, 298, 294, 289, 285, 281,
    277, 273, 268, 264, 260, 256, 252, 248, 244, 240, 236, 232, 228, 224, 220, 216,
    212, 209, 205, 201, 197, 194, 190, 186, 182, 179, 175, 171, 168, 164, 161, 157,
    153, 150, 146, 143, 139, 136, 132, 129, 125, 122, 119, 115, 112, 109, 105, 102,
    99, 95, 92, 89, 86, 82, 79, 76, 73, 70, 66, 63, 60, 57, 54, 51,
    48, 45, 42, 38, 35, 32, 29, 26, 23, 20, 18, 15, 12, 9, 6, 3,
];

/// Cost of a false symbol.
#[inline]
pub fn cost_zero(prob: u8) -> u32 {
    u32::from(PROB_COST[usize::from(prob)])
}

/// Cost of a true symbol.
#[inline]
pub fn cost_one(prob: u8) -> u32 {
    u32::from(PROB_COST[usize::from(prob.wrapping_neg())])
}

#[inline]
pub fn cost_bit(prob: u8, bit: bool) -> u32 {
    if bit {
        cost_one(prob)
    } else {
        cost_zero(prob)
    }
}

/// Cost of `counts[0]` false and `counts[1]` true symbols. Wraps like the original.
#[inline]
pub fn cost_branch(counts: [u32; 2], prob: u8) -> u32 {
    counts[0]
        .wrapping_mul(cost_zero(prob))
        .wrapping_add(counts[1].wrapping_mul(cost_one(prob)))
}

/// Cost of every value of a tree. Values that the tree does not have keep a cost of zero.
pub fn tree_costs<const N: usize>(tree: &[i8], probs: &[u8]) -> [i32; N] {
    let mut costs = [0; N];
    // Children always come after their parent, so one pass is enough.
    let mut node_costs = [0i32; 16];
    for (node, children) in tree.chunks_exact(2).enumerate() {
        for (bit, &child) in children.iter().enumerate() {
            let cost = node_costs[node] + cost_bit(probs[node], bit == 1) as i32;
            if child <= 0 {
                costs[usize::from(child.unsigned_abs())] = cost;
            } else {
                node_costs[child as usize / 2] = cost;
            }
        }
    }
    costs
}

/// Turns the counts of the values of a tree into the counts of both branches of each node.
pub fn branch_counts<const NODES: usize>(tree: &[i8], counts: &[u32]) -> [[u32; 2]; NODES] {
    let mut branches = [[0u32; 2]; NODES];
    for node in (0..tree.len() / 2).rev() {
        for bit in 0..2 {
            let child = tree[node * 2 + bit];
            branches[node][bit] = if child <= 0 {
                counts[usize::from(child.unsigned_abs())]
            } else {
                let [zeros, ones] = branches[child as usize / 2];
                zeros + ones
            };
        }
    }
    branches
}

/// Probability that best describes these counts (`get_binary_prob`).
pub fn binary_prob(counts: [u32; 2]) -> u8 {
    let total = counts[0] + counts[1];
    if total == 0 {
        return 128;
    }
    let prob = (u64::from(counts[0]) * 256 + u64::from(total >> 1)) / u64::from(total);
    prob.clamp(1, 255) as u8
}

/// The path to one value: its bits, first one highest, and their number.
type Path = (u8, u8);

const fn paths<const N: usize>(tree: &[i8]) -> [Path; N] {
    let mut paths = [(0, 0); N];
    let mut nodes = [(0u8, 0u8); 16];
    let mut i = 0;
    while i < tree.len() {
        let (bits, len) = nodes[i / 2];
        // Truncation is fine: `write_tree` only uses the bits for trees of up to 8 levels.
        let path = (bits * 2 + (i % 2) as u8, len + 1);
        if tree[i] <= 0 {
            paths[-tree[i] as usize] = path;
        } else {
            nodes[tree[i] as usize / 2] = path;
        }
        i += 1;
    }
    paths
}

/// A tree with the path to each of its values.
pub struct Tree<const N: usize> {
    tree: &'static [i8],
    paths: [Path; N],
}

impl<const N: usize> Tree<N> {
    const fn new(tree: &'static [i8]) -> Self {
        Tree {
            tree,
            paths: paths(tree),
        }
    }

    /// Writes `value` with the probabilities of the nodes.
    #[inline]
    pub fn write(&self, encoder: &mut BoolEncoder, probs: &[u8], value: usize) {
        let (bits, len) = self.paths[value];
        let mut node = 0;
        for shift in (0..len).rev() {
            let bit = usize::from((bits >> shift) & 1);
            encoder.write(bit == 1, probs[node]);
            node = self.tree[node * 2 + bit].max(0) as usize / 2;
        }
    }
}

pub static PARTITION: Tree<4> = Tree::new(&PARTITION_TREE);
pub static INTRA_MODE: Tree<10> = Tree::new(&INTRA_MODE_TREE);
/// The values are `mode - NEARESTMV`.
pub static INTER_MODE: Tree<4> = Tree::new(&INTER_MODE_TREE);
pub static INTERP_FILTER: Tree<3> = Tree::new(&INTERP_FILTER_TREE);
pub static MV_JOINT: Tree<4> = Tree::new(&MV_JOINT_TREE);
pub static MV_CLASS: Tree<11> = Tree::new(&MV_CLASS_TREE);
pub static MV_FRACTION: Tree<4> = Tree::new(&MV_FR_TREE);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::boolcoder::BoolDecoder;

    #[test]
    fn decoder_reads_back_tree_values() {
        let probs = [200, 90, 140, 30, 128, 250, 77, 128, 9];
        let mut encoder = BoolEncoder::new(Vec::new());
        for value in 0..10 {
            INTRA_MODE.write(&mut encoder, &probs, value);
        }
        for value in 0..4 {
            INTER_MODE.write(&mut encoder, &probs, value);
        }
        let data = encoder.finish().expect("there is enough memory");
        let mut decoder = BoolDecoder::new(&data).expect("the marker bit is valid");
        for value in 0..10 {
            assert_eq!(decoder.read_tree(&INTRA_MODE_TREE, &probs), value);
        }
        for value in 0..4 {
            assert_eq!(decoder.read_tree(&INTER_MODE_TREE, &probs), value);
        }
    }

    #[test]
    fn costs_and_counts_follow_the_tree() {
        let probs = [128, 64, 192];
        let costs: [i32; 4] = tree_costs(&PARTITION_TREE, &probs);
        assert_eq!(costs[0], 512);
        assert_eq!(costs[1], 512 + 1024);
        let expected = 512 + i32::from(PROB_COST[192]) + i32::from(PROB_COST[64]);
        assert_eq!(costs[3], expected);
        let branches: [[u32; 2]; 3] = branch_counts(&PARTITION_TREE, &[1, 2, 3, 4]);
        assert_eq!(branches, [[1, 9], [2, 7], [3, 4]]);
    }
}
