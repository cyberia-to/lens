//! The CPU backend.

use super::*;

/// The CPU backend: hemera's lane-interleaved kernel and nebu's NTT across
/// the machine's threads.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cpu;

/// States per CPU work unit (a multiple of hemera's 16-lane batch).
const CPU_CHUNK: usize = 256;
/// Nonces per CPU worker and round of grinding.
const GRIND_BATCH: u64 = 1 << 12;

pub(super) fn permute_slice(states: &mut [State]) {
    // SAFETY: hemera's Goldilocks is `repr(transparent)` over `u64` and
    // every canonical limb is a valid representative.
    let h: &mut [[HG; 16]] =
        unsafe { core::slice::from_raw_parts_mut(states.as_mut_ptr().cast(), states.len()) };
    cyber_hemera::permutation::permute_batch(h);
    for s in states.iter_mut() {
        for x in s.iter_mut() {
            *x = HG::new(*x).as_canonical_u64();
        }
    }
}

impl Backend for Cpu {
    fn name(&self) -> &'static str {
        "cpu"
    }

    fn permute(&self, states: &mut [State]) {
        let t = crate::par::threads();
        if t == 1 || states.len() < 2 * CPU_CHUNK {
            return permute_slice(states);
        }
        let chunk = states.len().div_ceil(t).next_multiple_of(16);
        std::thread::scope(|s| {
            for c in states.chunks_mut(chunk) {
                s.spawn(move || permute_slice(c));
            }
        });
    }

    fn grind(&self, template: &State, inject: Inject, bits: u32) -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        assert!((1..64).contains(&bits), "grinding bits in 1..64");
        let mask = (1u64 << bits) - 1;
        // Workers claim consecutive batches from a shared counter and stop
        // once a claimed batch starts at or beyond the best nonce found:
        // every batch below the final best was claimed and searched in
        // full, so the result is the least passing nonce.
        let next = AtomicU64::new(0);
        let best = AtomicU64::new(u64::MAX);
        let work = || {
            let mut st: Vec<State> = Vec::with_capacity(GRIND_BATCH as usize);
            loop {
                let from = next.fetch_add(GRIND_BATCH, Relaxed);
                if from >= best.load(Relaxed) {
                    return;
                }
                st.clear();
                st.extend((from..from + GRIND_BATCH).map(|n| inject.apply(template, n)));
                permute_slice(&mut st);
                if let Some(i) = st.iter().position(|y| y[0] & mask == 0) {
                    best.fetch_min(from + i as u64, Relaxed);
                }
            }
        };
        let workers = crate::par::threads();
        std::thread::scope(|s| {
            for _ in 1..workers {
                s.spawn(work);
            }
            work();
        });
        best.into_inner()
    }

    fn sponge(&self, init: &State, rate: usize, blocks: usize, lanes: &[u64]) -> Vec<[u64; 4]> {
        assert!(
            (1..=16).contains(&rate) && blocks >= 1 && lanes.len().is_multiple_of(rate * blocks)
        );
        let items = lanes.len() / (rate * blocks);
        let per_item = rate * blocks;
        let run = |first: usize, out: &mut [[u64; 4]]| {
            let mut st: Vec<State> = vec![*init; out.len()];
            for b in 0..blocks {
                for (k, s) in st.iter_mut().enumerate() {
                    let at = (first + k) * per_item + b * rate;
                    s[..rate].copy_from_slice(&lanes[at..at + rate]);
                }
                permute_slice(&mut st);
            }
            for (o, s) in out.iter_mut().zip(&st) {
                o.copy_from_slice(&s[..4]);
            }
        };
        let mut out = vec![[0u64; 4]; items];
        let t = crate::par::threads();
        if t == 1 || items < 2 * CPU_CHUNK {
            run(0, &mut out);
            return out;
        }
        let chunk = items.div_ceil(t).next_multiple_of(16);
        std::thread::scope(|s| {
            for (i, c) in out.chunks_mut(chunk).enumerate() {
                let run = &run;
                s.spawn(move || run(i * chunk, c));
            }
        });
        out
    }

    fn line_sums(
        &self,
        prog: &crate::program::Program,
        cols: &[crate::program::Limbs],
        weights: &[crate::program::Limbs],
        xs: &[u64],
    ) -> Vec<crate::program::Limbs> {
        use crate::program::{from_fp3, to_fp3};
        let pairs = weights.len();
        let len = 2 * pairs;
        let ncols = prog.inputs as usize;
        assert_eq!(cols.len(), ncols * len, "cols");
        let part = |lo: usize, hi: usize| {
            let mut sums = vec![Fp3::ZERO; xs.len()];
            let mut ins = vec![Fp3::ZERO; ncols];
            let mut regs = Vec::new();
            for i in lo..hi {
                let g = to_fp3(weights[i]);
                if g == Fp3::ZERO {
                    continue;
                }
                for (k, &x) in xs.iter().enumerate() {
                    let xf = Goldilocks::new(x);
                    for (c, v) in ins.iter_mut().enumerate() {
                        let a = to_fp3(cols[c * len + 2 * i]);
                        let b = to_fp3(cols[c * len + 2 * i + 1]);
                        let d = b - a;
                        *v = a + Fp3::new(d.c0 * xf, d.c1 * xf, d.c2 * xf);
                    }
                    sums[k] += g * prog.eval(&ins, &mut regs);
                }
            }
            sums
        };
        let t = crate::par::threads();
        let chunk = pairs.div_ceil(t).max(1);
        let parts: Vec<Vec<Fp3>> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..pairs)
                .step_by(chunk)
                .map(|lo| s.spawn(move || part(lo, (lo + chunk).min(pairs))))
                .collect();
            hs.into_iter()
                .map(|h| h.join().expect("line sums"))
                .collect()
        });
        let mut out = vec![Fp3::ZERO; xs.len()];
        for p in parts {
            for (o, v) in out.iter_mut().zip(p) {
                *o += v;
            }
        }
        out.into_iter().map(from_fp3).collect()
    }

    fn coset_ntt(&self, coeffs: &[u64], shifts: &[u64]) -> Vec<Vec<u64>> {
        let one = |s: u64| {
            let shift = Goldilocks::new(s);
            let mut v = Vec::with_capacity(coeffs.len());
            let mut w = Goldilocks::ONE;
            for &c in coeffs {
                v.push(Goldilocks::new(c) * w);
                w *= shift;
            }
            nebu::ntt::ntt(&mut v);
            v.into_iter().map(|x| x.as_u64()).collect::<Vec<u64>>()
        };
        if shifts.len() > 1 && shifts.len() * coeffs.len() >= 1 << 14 {
            crate::par::par_map_min(shifts.len(), 2, |j| one(shifts[j]))
        } else {
            shifts.iter().map(|&s| one(s)).collect()
        }
    }
}

impl Cpu {
    /// One coset of every limb vector.
    pub(super) fn coset_ntt_one(&self, limbs: &[&[u64]], shift: u64) -> Vec<Vec<u64>> {
        limbs
            .iter()
            .map(|c| self.coset_ntt(c, &[shift]).pop().expect("one coset"))
            .collect()
    }
}
