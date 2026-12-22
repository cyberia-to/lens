//! Proof-of-work grinding and header mining on the adapter.

use super::*;

/// The largest grinding dispatch, in nonces (the first tries 2^bits).
const GRIND_DISPATCH: u64 = 1 << 22;

impl WebGpu {
    /// [`crate::mine`] on the adapter: the least `i < count` whose nonce
    /// `base + i` hashes below the job's target, or `None`. One dispatch of
    /// `count` nonces (one a thread); the host splits ranges so
    /// `base + count` never carries into the high word
    /// ([`crate::mine::no_carry`]).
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
        let found = g.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("found"),
            size: 4,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let read = g.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        g.queue.write_buffer(&found, 0, &u32::MAX.to_le_bytes());
        let threads = count as usize;
        let (_, _, row) = grid(threads);
        let mut p = u32s(&job.init);
        p.extend(u32s(job.blocks.as_flattened()));
        p.extend(u32s(&job.target));
        p.extend(u32s(&[base as u64, (base >> 64) as u64, job.tail]));
        p.extend([job.tail_lane as u32, count, row, 0, 0, 0]);
        let out = g.run(&g.mine, &found, &bytes(&p), threads, &read);
        let f = u32::from_le_bytes(out[..4].try_into().expect("4 bytes"));
        Ok((f != u32::MAX).then_some(f))
    }

    pub(super) fn gpu_grind(&self, template: &State, inject: Inject, bits: u32) -> u64 {
        assert!((1..64).contains(&bits), "grinding bits in 1..64");
        let g = self.lock();
        let found = g.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("found"),
            size: 4,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let read = g.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mask = (1u64 << bits) - 1;
        let lo_mask = if inject.lo_bits >= 64 {
            u64::MAX
        } else {
            (1u64 << inject.lo_bits) - 1
        };
        let mut base = 0u64;
        // the least nonce is expected near 2^bits: dispatches start
        // there and double (a fixed 2^22 after a 2^16 probe cost a
        // 16-bit grind 4M nonces in a third of the calls)
        let mut count = 1u64 << bits.clamp(12, GRIND_DISPATCH.trailing_zeros());
        loop {
            g.queue.write_buffer(&found, 0, &u32::MAX.to_le_bytes());
            // one nonce a thread
            let threads = count as usize;
            let (_, _, row) = grid(threads);
            let mut p = u32s(template);
            p.extend(u32s(&[base, mask, lo_mask]));
            p.extend([
                inject.lo as u32,
                inject.lo_shift,
                inject.hi as u32,
                inject.hi_shift,
                count as u32,
                row,
            ]);
            let out = g.run(&g.grind, &found, &bytes(&p), threads, &read);
            let f = u32::from_le_bytes(out[..4].try_into().expect("4 bytes"));
            if f != u32::MAX {
                return base + f as u64;
            }
            base += count;
            count = (2 * count).min(GRIND_DISPATCH);
        }
    }
}
