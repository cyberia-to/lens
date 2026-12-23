//! Coset leaves, Merkle levels, ragged coset groups and byte trees.

use super::*;

#[test]
fn coset_leaves_equal_the_reference() {
    use cyber_lens_rspcs::backend::{CosetLeaves, coset_leaves_reference, coset_values_reference};
    let mut r = 77u64;
    for s in backends() {
        for (members, limbs, log_k, log_n, log_w) in [
            (2usize, 1usize, 12u32, 16u32, 3u32),
            (2, 3, 12, 16, 4),
            (1, 3, 13, 16, 2),
        ] {
            let k = 1usize << log_k;
            let data: Vec<Vec<u64>> = (0..members * limbs)
                .map(|_| (0..k).map(|_| rng(&mut r) % P).collect())
                .collect();
            let mut init = [0u64; 16];
            init[9] = 2;
            let job = CosetLeaves {
                limbs: data.iter().map(|v| v.as_slice()).collect(),
                limbs_per_member: limbs,
                log_n,
                log_width: log_w,
                init,
                rate: 9,
            };
            let cosets = job.cosets();
            for range in [0..cosets, 3..5] {
                let mut vals = vec![0u64; job.limbs.len() * range.len() * k];
                match s.backend.coset_leaves_kept(&job, range.clone(), &mut vals) {
                    Some(got) => {
                        assert_eq!(
                            got,
                            coset_leaves_reference(&job, range.clone()),
                            "{} kept leaves {range:?}",
                            s.backend.name()
                        );
                        assert!(
                            vals == coset_values_reference(&job, range.clone()),
                            "{} kept values {range:?}",
                            s.backend.name()
                        );
                    }
                    None => assert!(
                        !required(s.backend.name()),
                        "{}: kept coset leaves declined",
                        s.backend.name()
                    ),
                }
                match s.backend.coset_leaves(&job, range.clone()) {
                    Some(got) => assert_eq!(
                        got,
                        coset_leaves_reference(&job, range.clone()),
                        "{} members {members} limbs {limbs} range {range:?}",
                        s.backend.name()
                    ),
                    None => assert!(
                        !required(s.backend.name()),
                        "{}: coset leaves declined",
                        s.backend.name()
                    ),
                }
            }
        }
    }
}

#[test]
fn merkle_levels_equal_the_reference() {
    use cyber_lens_rspcs::backend::merkle_levels_reference;
    let mut r = 31u64;
    for s in backends() {
        for arities in [
            vec![2usize; 13],
            vec![4, 4, 4, 4, 4, 4, 2],
            vec![2usize; 18],
        ] {
            let n: usize = arities.iter().product();
            let leaves: Vec<[u64; 4]> = (0..n)
                .map(|_| core::array::from_fn(|_| rng(&mut r) % P))
                .collect();
            match s.backend.merkle_levels(&leaves, &arities, 0x6e6f6465) {
                Some(got) => assert_eq!(
                    got,
                    merkle_levels_reference(&leaves, &arities, 0x6e6f6465),
                    "{} {arities:?}",
                    s.backend.name()
                ),
                None => assert!(
                    !required(s.backend.name()),
                    "{}: merkle levels declined",
                    s.backend.name()
                ),
            }
        }
    }
}

/// Coset counts that leave the 2-D block grid ragged (not a multiple of
/// its row): the regression of a run whose proof differed on WebGPU.
#[test]
fn ragged_coset_groups_equal_the_reference() {
    use cyber_lens_rspcs::backend::{CosetLeaves, coset_leaves_reference};
    let mut r = 4141u64;
    for s in backends() {
        // k = 2^21: 2^12 blocks a coset; 14 cosets = 57,344 blocks (rows of 32,768)
        let k = 1usize << 21;
        let data: Vec<Vec<u64>> = vec![(0..k).map(|_| rng(&mut r) % P).collect()];
        let mut init = [0u64; 16];
        init[9] = 2;
        let job = CosetLeaves {
            limbs: data.iter().map(|v| v.as_slice()).collect(),
            limbs_per_member: 1,
            log_n: 29,
            log_width: 4,
            init,
            rate: 9,
        };
        let range = 242..256;
        match s.backend.coset_leaves(&job, range.clone()) {
            Some(got) => {
                let want = coset_leaves_reference(&job, range.clone());
                assert!(
                    got == want,
                    "{}: ragged coset leaves differ at {:?}",
                    s.backend.name(),
                    got.iter().zip(&want).position(|(a, b)| a != b)
                );
            }
            None => assert!(
                !required(s.backend.name()),
                "{}: declined",
                s.backend.name()
            ),
        }
        let shifts: Vec<u64> = (0..14).map(|i| job.shift(242 + i)).collect();
        assert_eq!(
            s.backend.coset_ntt(&data[0], &shifts),
            Cpu.coset_ntt(&data[0], &shifts),
            "{}: ragged NTT",
            s.backend.name()
        );
    }
}

#[test]
fn byte_trees_equal_the_cpu_tree() {
    use cyber_lens_rspcs::backend::ByteTree;
    use cyber_lens_rspcs::merkle::Tree;
    let mut r = 77u64;
    for s in backends() {
        for (limbs, width, leaves) in [
            (1usize, 16usize, 1usize << 12),
            (3, 16, 1 << 12),
            (1, 32, 1 << 13),
            (3, 32, 1 << 12),
        ] {
            // canonical limbs plus a few non-canonical representatives (v + p)
            let symbols: Vec<u64> = (0..limbs * width * leaves)
                .map(|i| {
                    let v = rng(&mut r) % P;
                    if i % 97 == 0 && v < u64::MAX - P {
                        v + P
                    } else {
                        v
                    }
                })
                .collect();
            let job = ByteTree {
                symbols: &symbols,
                limbs,
                width,
                leaves,
            };
            let Some(levels) = s.backend.byte_tree(&job) else {
                assert!(
                    s.backend.name() != "metal" || !required("metal"),
                    "metal: byte tree declined"
                );
                continue;
            };
            let want = Tree::build_on_cpu(leaves, |j| {
                let mut b = Vec::with_capacity(width * limbs * 8);
                for t in 0..width {
                    for l in 0..limbs {
                        b.extend_from_slice(
                            &(symbols[(j + t * leaves) * limbs + l] % P).to_le_bytes(),
                        );
                    }
                }
                b
            });
            let root = levels.last().expect("root")[0];
            let mut rb = [0u8; 32];
            for i in 0..4 {
                rb[8 * i..8 * i + 8].copy_from_slice(&root[i].to_le_bytes());
            }
            assert_eq!(
                rb,
                *want.root().as_bytes(),
                "{} limbs {limbs} width {width}",
                s.backend.name()
            );
        }
    }
}
