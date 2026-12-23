//! Reed–Solomon coset leaves on the GPU: NTT, hemera leaf digests.

use super::ntt::{NttParams, stages, twiddles};
use super::*;

#[repr(C)]
#[derive(Clone, Copy)]
struct CosetLeafParams {
    init: [u64; 16],
    k: u32,
    per: u32,
    g: u32,
    w: u32,
    members: u32,
    limbs: u32,
    spb: u32,
    blocks: u32,
    rate: u32,
    pad: u32,
}

impl Metal {
    /// [`Backend::coset_leaves`]; with `values`, the coset values copied out.
    pub(super) fn leaves_of(
        &self,
        job: &CosetLeaves<'_>,
        cosets: core::ops::Range<usize>,
        values: Option<&mut [u64]>,
    ) -> Option<Vec<[u64; 4]>> {
        let (k, per, g) = (job.k(), job.per(), cosets.len());
        if k < MIN_NTT || job.rate > 16 || g == 0 || !k.is_power_of_two() {
            return None;
        }
        let log_k = k.trailing_zeros();
        let ml = job.limbs.len();
        let (spb, blocks) = job.blocks();
        let mut gd = self.lock();
        if gd.twiddles.as_ref().is_none_or(|(l, _)| *l != log_k) {
            gd.twiddles = None;
            let tw = twiddles(k);
            let b = gd.gpu.buffer(k * 8).expect("metal: twiddles");
            write(&b, &tw);
            gd.twiddles = Some((log_k, b));
        }
        let (need_c, need_v, need_o) = (ml * k * 8, ml * g * k * 8, g * per * 32);
        if gd
            .leaf_bufs
            .as_ref()
            .is_none_or(|(c, v, o)| c.size() < need_c || v.size() < need_v || o.size() < need_o)
        {
            gd.leaf_bufs = None;
            let c = gd
                .gpu
                .buffer(need_c.next_power_of_two())
                .expect("metal: coefficients");
            let v = gd
                .gpu
                .buffer(need_v.next_power_of_two())
                .expect("metal: coset values");
            let o = gd
                .gpu
                .buffer(need_o.next_power_of_two())
                .expect("metal: leaf digests");
            gd.leaf_bufs = Some((c, v, o));
        }
        let inner = &*gd;
        let (cbuf, vbuf, obuf) = inner.leaf_bufs.as_ref().expect("leaf buffers");
        for (j, l) in job.limbs.iter().enumerate() {
            // SAFETY: shared buffer of at least `ml·k` u64; no GPU work in flight
            unsafe {
                core::ptr::copy_nonoverlapping(
                    l.as_ptr(),
                    (cbuf.contents_ptr() as *mut u64).add(j * k),
                    k,
                )
            };
        }
        let shifts: Vec<u64> = cosets.clone().map(|s| job.shift(s)).collect();
        let sbuf = inner.gpu.buffer(g * 8).expect("metal: shifts");
        write(&sbuf, &shifts);
        let tw = &inner.twiddles.as_ref().expect("twiddles").1;
        let lp = CosetLeafParams {
            init: job.init,
            k: k as u32,
            per: per as u32,
            g: g as u32,
            w: 1 << job.log_width,
            members: job.members() as u32,
            limbs: job.limbs_per_member as u32,
            spb: spb as u32,
            blocks: blocks as u32,
            rate: job.rate as u32,
            pad: 0,
        };
        aruminium::autorelease_pool(|| {
            let cmd = inner.queue.commands().expect("metal: commands");
            let enc = cmd.encoder().expect("metal: encoder");
            let group = |p: &Pipeline| {
                let w = p.thread_execution_width().max(1);
                ((p.max_total_threads_per_threadgroup() / w).max(1) * w).min(256)
            };
            for j in 0..ml {
                let p0 = NttParams {
                    log_n: log_k,
                    span: 0,
                    cosets: g as u32,
                    pad: 0,
                };
                inner.scatter.bind(&enc);
                enc.bind_buffer(cbuf, j * k * 8, 0);
                enc.bind_buffer(vbuf, j * g * k * 8, 1);
                enc.bind_buffer(&sbuf, 0, 2);
                enc.push(bytes_of(&p0), 3);
                enc.launch((g * k, 1, 1), (group(&inner.scatter), 1, 1));
                stages(inner, &enc, vbuf, j * g * k * 8, tw, log_k, g, &group);
            }
            inner.leaves.bind(&enc);
            enc.bind_buffer(vbuf, 0, 0);
            enc.bind_buffer(obuf, 0, 1);
            enc.push(bytes_of(&lp), 2);
            enc.launch(
                ((g * per).div_ceil(self.k), 1, 1),
                (group(&inner.leaves), 1, 1),
            );
            enc.finish();
            cmd.submit();
            cmd.wait();
            if let Some(e) = cmd.error() {
                panic!("metal coset leaves: {e}");
            }
        });
        let mut out = vec![[0u64; 4]; g * per];
        read(obuf, &mut out);
        if let Some(v) = values {
            assert_eq!(v.len(), ml * g * k, "coset values");
            read(vbuf, v);
        }
        Some(out)
    }
}
