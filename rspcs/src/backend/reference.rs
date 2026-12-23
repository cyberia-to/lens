//! The CPU definitions every backend is checked against.

use super::cpu::permute_slice;
use super::*;

/// The definition of [`Backend::merkle_levels`] on the CPU.
pub fn merkle_levels_reference(
    leaves: &[[u64; 4]],
    arities: &[usize],
    tag: u64,
) -> Vec<Vec<[u64; 4]>> {
    let mut out: Vec<Vec<[u64; 4]>> = Vec::new();
    let mut cur = leaves.to_vec();
    for &a in arities {
        let mut st: Vec<State> = cur
            .chunks_exact(a)
            .map(|ch| {
                let mut s = [0u64; 16];
                for (i, d) in ch.iter().enumerate() {
                    s[4 * i..4 * i + 4].copy_from_slice(d);
                }
                if a == 2 {
                    s[8] = tag;
                }
                s
            })
            .collect();
        Cpu.permute(&mut st);
        cur = st.iter().map(|x| [x[0], x[1], x[2], x[3]]).collect();
        out.push(cur.clone());
    }
    out
}

/// The definition of [`Backend::coset_leaves`] on the CPU (the reference
/// the device backends are tested against).
pub fn coset_leaves_reference(
    job: &CosetLeaves<'_>,
    cosets: core::ops::Range<usize>,
) -> Vec<[u64; 4]> {
    let (k, w, per, l) = (
        job.k(),
        1usize << job.log_width,
        job.per(),
        job.limbs_per_member,
    );
    let (spb, blocks) = job.blocks();
    let mut out = Vec::new();
    for s in cosets {
        let vals = Cpu.coset_ntt_one(&job.limbs, job.shift(s));
        let mut st: Vec<State> = vec![job.init; per];
        for b in 0..blocks {
            for (a, x) in st.iter_mut().enumerate() {
                let mut lane = 0;
                for j in 0..spb {
                    let t = b * spb + j;
                    if t >= job.members() * w {
                        break;
                    }
                    let (m, tt) = (t / w, t % w);
                    for q in 0..l {
                        x[lane + q] = vals[m * l + q][a + tt * per];
                    }
                    lane += l;
                }
                for y in x.iter_mut().take(job.rate).skip(lane) {
                    *y = 0;
                }
            }
            permute_slice(&mut st);
        }
        out.extend(st.iter().map(|x| [x[0], x[1], x[2], x[3]]));
        let _ = k;
    }
    out
}

/// The coset values [`Backend::coset_leaves_kept`] writes, on the CPU.
pub fn coset_values_reference(job: &CosetLeaves<'_>, cosets: core::ops::Range<usize>) -> Vec<u64> {
    let (k, g) = (job.k(), cosets.len());
    let mut out = vec![0u64; job.limbs.len() * g * k];
    for (c, s) in cosets.enumerate() {
        for (j, v) in Cpu
            .coset_ntt_one(&job.limbs, job.shift(s))
            .into_iter()
            .enumerate()
        {
            out[(j * g + c) * k..(j * g + c + 1) * k].copy_from_slice(&v);
        }
    }
    out
}
