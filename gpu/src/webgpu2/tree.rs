//! Streamed Reed–Solomon leaves and Merkle levels on the device.

use super::ntt::twiddles;
use super::*;

pub fn coset_leaves(
    c: &Ctx<'_>,
    job: &CosetLeaves<'_>,
    cosets: core::ops::Range<usize>,
    values: Option<&mut [u64]>,
) -> Option<Vec<[u64; 4]>> {
    let (k, per, g) = (job.k(), job.per(), cosets.len());
    let ml = job.limbs.len();
    let vals_bytes = (ml * g * k * 8) as u64;
    if k < 1 << 12
        || job.rate > 16
        || g == 0
        || vals_bytes > c.max_storage
        || ((g * k * 8) % 256) != 0
    {
        return None;
    }
    let log_k = k.trailing_zeros();
    let (spb, blocks) = job.blocks();
    let coef: Vec<u64> = job.limbs.iter().flat_map(|l| l.iter().copied()).collect();
    let coefb = c.storage(&limbs_bytes(&coef), false);
    let shifts: Vec<u64> = cosets.clone().map(|s| job.shift(s)).collect();
    let sh = c.storage(&limbs_bytes(&shifts), false);
    let tw = c.storage(&limbs_bytes(&twiddles(k)), false);
    let vals = c.empty(vals_bytes);
    let out = c.empty((g * per * 32) as u64);
    let mut enc = c.encoder();
    for j in 0..ml {
        c.ntt(
            &mut enc,
            &coefb,
            (j * k * 8) as u64,
            &vals,
            (j * g * k * 8) as u64,
            &sh,
            &tw,
            log_k,
            g,
        );
    }
    // the NTTs first, then the leaves in bounded submissions (a long
    // command buffer on a busy GPU is the suspect of a run whose proof
    // differed; see the audit)
    c.queue.submit([enc.finish()]);
    let total = g * per;
    for first in (0..total).step_by(LEAF_CHUNK) {
        let n = LEAF_CHUNK.min(total - first);
        let (x, y, row) = grid(n);
        let mut words = u32s(&job.init);
        words.extend([
            k as u32,
            per as u32,
            g as u32,
            1 << job.log_width,
            job.members() as u32,
            job.limbs_per_member as u32,
            spb as u32,
            blocks as u32,
            job.rate as u32,
            row,
            first as u32,
            n as u32,
        ]);
        let u = c.uniform(&words);
        let mut e = c.encoder();
        c.pass(
            &mut e,
            &c.ext.leaves,
            &[
                (0, c.consts.as_entire_binding()),
                (1, vals.as_entire_binding()),
                (2, out.as_entire_binding()),
                (3, u.as_entire_binding()),
            ],
            (x, y),
        );
        c.queue.submit([e.finish()]);
        c.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("webgpu: poll");
    }
    if let Some(v) = values {
        assert_eq!(v.len(), ml * g * k, "coset values");
        let raw = c.submit_read(c.encoder(), &vals, 0, vals_bytes);
        for (x, b) in v.iter_mut().zip(raw.chunks_exact(8)) {
            *x = u64::from_le_bytes(b.try_into().expect("8"));
        }
    }
    let enc = c.encoder();
    let raw = c.submit_read(enc, &out, 0, (g * per * 32) as u64);
    Some(
        raw.chunks_exact(32)
            .map(|d| {
                core::array::from_fn(|i| {
                    u64::from_le_bytes(d[8 * i..8 * i + 8].try_into().expect("8"))
                })
            })
            .collect(),
    )
}

pub fn merkle_levels(
    c: &Ctx<'_>,
    leaves: &[[u64; 4]],
    arities: &[usize],
    tag: u64,
) -> Option<Vec<Vec<[u64; 4]>>> {
    if leaves.len() < 1 << 12
        || (leaves.len() * 32) as u64 > c.max_storage
        || arities.iter().any(|&a| a != 2 && a != 4)
    {
        return None;
    }
    let mut enc = c.encoder();
    let mut src = c.storage(&limbs_bytes(leaves.as_flattened()), true);
    let mut n = leaves.len();
    let mut bufs = Vec::with_capacity(arities.len());
    for &a in arities {
        n /= a;
        let dst = c.empty((n * 32) as u64);
        let t = u32s(&[tag]);
        // bounded submissions per level
        for first in (0..n).step_by(NODE_CHUNK) {
            let m = NODE_CHUNK.min(n - first);
            // one node a thread
            let (x, y, row) = grid(m);
            let u = c.uniform(&[
                n as u32,
                a as u32,
                row,
                first as u32,
                t[0],
                t[1],
                m as u32,
                0,
            ]);
            c.pass(
                &mut enc,
                &c.ext.level,
                &[
                    (0, c.consts.as_entire_binding()),
                    (1, src.as_entire_binding()),
                    (2, dst.as_entire_binding()),
                    (3, u.as_entire_binding()),
                ],
                (x, y),
            );
            c.queue
                .submit([core::mem::replace(&mut enc, c.encoder()).finish()]);
            c.device
                .poll(wgpu::PollType::wait_indefinitely())
                .expect("webgpu: poll");
        }
        bufs.push((dst.clone(), n));
        src = dst;
    }
    // every level into one read buffer
    let total: usize = bufs.iter().map(|b| b.1).sum();
    let all = c.empty((total * 32) as u64);
    let mut at = 0u64;
    for (b, m) in &bufs {
        enc.copy_buffer_to_buffer(b, 0, &all, at, (*m * 32) as u64);
        at += (*m * 32) as u64;
    }
    let raw = c.submit_read(enc, &all, 0, (total * 32) as u64);
    let digests: Vec<[u64; 4]> = raw
        .chunks_exact(32)
        .map(|d| {
            core::array::from_fn(|i| u64::from_le_bytes(d[8 * i..8 * i + 8].try_into().expect("8")))
        })
        .collect();
    let mut out = Vec::with_capacity(bufs.len());
    let mut i = 0;
    for (_, m) in &bufs {
        out.push(digests[i..i + m].to_vec());
        i += m;
    }
    Some(out)
}

pub async fn merkle_levels_async(
    c: &Ctx<'_>,
    leaves: &[[u64; 4]],
    arities: &[usize],
    tag: u64,
) -> Option<Vec<Vec<[u64; 4]>>> {
    if leaves.is_empty()
        || (leaves.len() * 32) as u64 > c.max_storage
        || arities.iter().any(|&a| a != 2 && a != 4)
    {
        return None;
    }
    let mut enc = c.encoder();
    let mut src = c.storage(&limbs_bytes(leaves.as_flattened()), true);
    let mut n = leaves.len();
    let mut bufs = Vec::with_capacity(arities.len());
    for &a in arities {
        n /= a;
        let dst = c.empty((n * 32) as u64);
        let (x, y, row) = grid(n);
        let t = u32s(&[tag]);
        let u = c.uniform(&[n as u32, a as u32, row, 0, t[0], t[1], n as u32, 0]);
        c.pass(
            &mut enc,
            &c.ext.level,
            &[
                (0, c.consts.as_entire_binding()),
                (1, src.as_entire_binding()),
                (2, dst.as_entire_binding()),
                (3, u.as_entire_binding()),
            ],
            (x, y),
        );
        bufs.push((dst.clone(), n));
        src = dst;
    }
    let total: usize = bufs.iter().map(|b| b.1).sum();
    let all = c.empty((total * 32) as u64);
    let mut at = 0u64;
    for (b, m) in &bufs {
        enc.copy_buffer_to_buffer(b, 0, &all, at, (*m * 32) as u64);
        at += (*m * 32) as u64;
    }
    let read = c.submit_copy(enc, &all, 0, (total * 32) as u64);
    let raw = c.read_async(read, (total * 32) as u64).await;
    let digests: Vec<[u64; 4]> = raw
        .chunks_exact(32)
        .map(|d| {
            core::array::from_fn(|i| u64::from_le_bytes(d[8 * i..8 * i + 8].try_into().expect("8")))
        })
        .collect();
    let mut out = Vec::with_capacity(bufs.len());
    let mut i = 0;
    for (_, m) in &bufs {
        out.push(digests[i..i + m].to_vec());
        i += m;
    }
    Some(out)
}
