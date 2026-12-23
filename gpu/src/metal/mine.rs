//! Proof-of-work grinding and mining on the GPU.

use super::*;

/// The largest grinding dispatch, in nonces (the first tries 2^bits).
const GRIND_DISPATCH: u64 = 1 << 22;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct GrindParams {
    base: u64,
    mask: u64,
    lo_mask: u64,
    lo: u32,
    lo_shift: u32,
    hi: u32,
    hi_shift: u32,
    count: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct MineParams {
    init: [u64; 16],
    blocks: [u64; 32],
    target: [u64; 4],
    base_lo: u64,
    base_hi: u64,
    tail: u64,
    tail_lane: u32,
    count: u32,
}

impl Metal {
    pub(super) fn gpu_grind(&self, template: &State, inject: Inject, bits: u32) -> u64 {
        assert!((1..64).contains(&bits), "grinding bits in 1..64");
        let g = self.lock();
        write(&g.tpl, template);
        let mut base = 0u64;
        // the least nonce is expected near 2^bits: dispatches start
        // there and double (a fixed 2^22 after a 2^16 probe cost a
        // 16-bit grind 4M nonces in a third of the calls)
        let mut count = 1u64 << bits.clamp(12, GRIND_DISPATCH.trailing_zeros());
        loop {
            write(&g.found, &[u32::MAX]);
            let p = GrindParams {
                base,
                mask: (1u64 << bits) - 1,
                lo_mask: if inject.lo_bits >= 64 {
                    u64::MAX
                } else {
                    (1u64 << inject.lo_bits) - 1
                },
                lo: inject.lo as u32,
                lo_shift: inject.lo_shift,
                hi: inject.hi as u32,
                hi_shift: inject.hi_shift,
                count: count as u32,
                pad: 0,
            };
            write(&g.params, &[p]);
            run(
                &g,
                &g.grind,
                &[(&g.tpl, 0), (&g.found, 1), (&g.params, 2)],
                None,
                (count as usize).div_ceil(self.k),
            )
            .expect("metal grind");
            let mut f = [0u32];
            read(&g.found, &mut f);
            if f[0] != u32::MAX {
                return base + f[0] as u64;
            }
            base += count;
            count = (2 * count).min(GRIND_DISPATCH);
        }
    }

    /// [`crate::mine`] on the GPU: the least `i < count` whose nonce
    /// `base + i` hashes below the job's target, or `None`. `count` is one
    /// dispatch (`K` nonces a thread); the host picks it for its latency
    /// budget and splits ranges so `base + count` never carries into the
    /// high word ([`crate::mine::no_carry`]).
    pub fn mine(
        &self,
        job: &crate::mine::Job,
        base: u128,
        count: u32,
    ) -> Result<Option<u32>, String> {
        assert!(
            crate::mine::no_carry(base, count),
            "mine: nonce range crosses 2^64"
        );
        if count == 0 {
            return Ok(None);
        }
        let g = self.lock();
        write(&g.found, &[u32::MAX]);
        let mut blocks = [0u64; 32];
        for (b, block) in job.blocks.iter().enumerate() {
            blocks[8 * b..8 * b + 8].copy_from_slice(block);
        }
        let p = MineParams {
            init: job.init,
            blocks,
            target: job.target,
            base_lo: base as u64,
            base_hi: (base >> 64) as u64,
            tail: job.tail,
            tail_lane: job.tail_lane as u32,
            count,
        };
        write(&g.mine_params, &[p]);
        run(
            &g,
            &g.mine,
            &[(&g.mine_params, 0), (&g.found, 1)],
            None,
            (count as usize).div_ceil(self.k),
        )?;
        let mut f = [0u32];
        read(&g.found, &mut f);
        Ok((f[0] != u32::MAX).then_some(f[0]))
    }
}
