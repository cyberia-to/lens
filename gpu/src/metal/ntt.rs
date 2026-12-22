//! Coset NTTs on the GPU: radix-2 stages, the first fused in threadgroup memory.

use super::*;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct NttParams {
    pub(super) log_n: u32,
    pub(super) span: u32,
    pub(super) cosets: u32,
    pub(super) pad: u32,
}

/// Coset NTTs below this length run on the CPU backend.
pub const MIN_NTT: usize = 1 << 12;

impl Metal {
    pub(super) fn gpu_coset_ntt(&self, coeffs: &[u64], shifts: &[u64]) -> Vec<Vec<u64>> {
        let n = coeffs.len();
        if n < MIN_NTT || shifts.is_empty() {
            return Cpu.coset_ntt(coeffs, shifts);
        }
        assert!(n.is_power_of_two() && n <= 1 << 31);
        let log_n = n.trailing_zeros();
        let mut g = self.lock();
        if g.twiddles.as_ref().is_none_or(|(l, _)| *l != log_n) {
            g.twiddles = None;
            let tw = twiddles(n);
            let b = g.gpu.buffer(n * 8).expect("metal: twiddles");
            write(&b, &tw);
            g.twiddles = Some((log_n, b));
        }
        let inner = &*g;
        let tw = &inner.twiddles.as_ref().expect("twiddles").1;
        let total = n * shifts.len();
        let cbuf = inner.gpu.buffer(n * 8).expect("metal: coefficients");
        write(&cbuf, coeffs);
        let sbuf = inner.gpu.buffer(shifts.len() * 8).expect("metal: shifts");
        write(&sbuf, shifts);
        let data = inner.gpu.buffer(total * 8).expect("metal: cosets");
        let cosets = shifts.len() as u32;
        aruminium::autorelease_pool(|| {
            let cmd = inner.queue.commands().expect("metal: commands");
            let enc = cmd.encoder().expect("metal: encoder");
            let group = |p: &Pipeline| {
                let w = p.thread_execution_width().max(1);
                ((p.max_total_threads_per_threadgroup() / w).max(1) * w).min(256)
            };
            let p0 = NttParams {
                log_n,
                span: 0,
                cosets,
                pad: 0,
            };
            inner.scatter.bind(&enc);
            enc.bind_buffer(&cbuf, 0, 0);
            enc.bind_buffer(&data, 0, 1);
            enc.bind_buffer(&sbuf, 0, 2);
            enc.push(bytes_of(&p0), 3);
            enc.launch((total, 1, 1), (group(&inner.scatter), 1, 1));
            stages(inner, &enc, &data, 0, tw, log_n, cosets as usize, &group);
            enc.finish();
            cmd.submit();
            cmd.wait();
            if let Some(e) = cmd.error() {
                panic!("metal ntt: {e}");
            }
        });
        let mut flat = vec![0u64; total];
        read(&data, &mut flat);
        flat.chunks_exact(n).map(<[u64]>::to_vec).collect()
    }
}

/// Encode the radix-2 stages of `cosets` NTTs of `2^log_n` in `buf` from
/// `off`: the first `min(log_n, 11)` in threadgroup memory in one dispatch,
/// the rest one dispatch each.
pub(super) fn stages(
    inner: &Inner,
    enc: &aruminium::Encoder,
    buf: &Buffer,
    off: usize,
    tw: &Buffer,
    log_n: u32,
    cosets: usize,
    group: &dyn Fn(&Pipeline) -> usize,
) {
    let total = cosets << log_n;
    // a block needs 2^(fused − 1) threads in one threadgroup
    let max_t = inner.block.max_total_threads_per_threadgroup().max(1);
    let fused = log_n.min(BLOCK_LOG).min(max_t.ilog2() + 1);
    if fused >= 1 {
        inner.block.bind(&enc);
        enc.bind_buffer(buf, off, 0);
        enc.bind_buffer(tw, 0, 1);
        let p = NttParams {
            log_n,
            span: fused,
            cosets: cosets as u32,
            pad: 0,
        };
        enc.push(bytes_of(&p), 2);
        enc.launch_groups((total >> fused, 1, 1), (1 << (fused - 1), 1, 1));
    }
    inner.stage.bind(&enc);
    enc.bind_buffer(buf, off, 0);
    enc.bind_buffer(tw, 0, 1);
    for st in fused..log_n {
        let p = NttParams {
            log_n,
            span: 1 << st,
            cosets: cosets as u32,
            pad: 0,
        };
        enc.push(bytes_of(&p), 2);
        enc.launch((total / 2, 1, 1), (group(&inner.stage), 1, 1));
    }
}

/// Stages fused in threadgroup memory (2^11 elements: 16 KiB).
const BLOCK_LOG: u32 = 11;

/// `tw[h + i] = ω_{2h}^i` for every stage span `h < n` (nebu's roots:
/// `ω_m = 7^((p−1)/m)`).
pub(super) fn twiddles(n: usize) -> Vec<u64> {
    use nebu::Goldilocks as G;
    let mut tw = vec![0u64; n.max(2)];
    let mut h = 1;
    while h < n {
        let w = G::new(7).exp((nebu::field::P - 1) / (2 * h) as u64);
        let mut x = G::ONE;
        for i in 0..h {
            tw[h + i] = x.as_u64();
            x *= w;
        }
        h *= 2;
    }
    tw
}
