//! Line sessions on the device: zerocheck columns stay resident.

use super::*;

/// A line session: columns resident in two storage buffers (ping-pong).
pub struct Session<'a> {
    w: &'a crate::webgpu::WebGpu,
    prog: &'a Program,
    progb: wgpu::Buffer,
    consts_at: u32,
    cols: [wgpu::Buffer; 2],
    cur: usize,
    ncols: usize,
    stride: usize,
    len: usize,
}

pub fn session<'a>(
    c: &Ctx<'_>,
    w: &'a crate::webgpu::WebGpu,
    prog: &'a Program,
    cols: &[Limbs],
    len: usize,
) -> Option<Session<'a>> {
    let bytes_cols = (cols.len() * 24) as u64;
    if prog.regs > 160 || len < 2 || cols.len() % len != 0 || bytes_cols > c.max_storage {
        return None;
    }
    let mut pw: Vec<u32> = prog
        .ops
        .iter()
        .flat_map(|o| [o.code as u32, o.a, o.b, o.dst])
        .collect();
    let consts_at = pw.len() as u32;
    pw.extend(u32s(prog.consts.as_flattened()));
    let progb = c.storage(&bytes(&pw), false);
    let a = c.storage(&limbs_bytes(cols.as_flattened()), true);
    let b = c.empty(bytes_cols);
    Some(Session {
        w,
        prog,
        progb,
        consts_at,
        cols: [a, b],
        cur: 0,
        ncols: cols.len() / len,
        stride: len,
        len,
    })
}

impl LineSession for Session<'_> {
    fn sums(&mut self, weights: &[Limbs], xs: &[u64]) -> Vec<Limbs> {
        let pairs = self.len / 2;
        assert_eq!(weights.len(), pairs, "weights");
        let nx = xs.len();
        assert!(nx > 0 && nx <= 16);
        self.w.with_ctx(|c| {
            let wb = c.storage(&limbs_bytes(weights.as_flattened()), false);
            let mut xa = vec![0u64; 16];
            xa[..nx].copy_from_slice(xs);
            let per = ((1usize << 16) / nx).max(1);
            let mut sums = vec![Fp3::ZERO; nx];
            for first in (0..pairs).step_by(per) {
                let n = per.min(pairs - first);
                let threads = n * nx;
                let out = c.empty((threads * 24) as u64);
                let (x, y, row) = grid(threads);
                let mut words = vec![
                    self.prog.ops.len() as u32,
                    self.ncols as u32,
                    self.stride as u32,
                    nx as u32,
                    threads as u32,
                    first as u32,
                    self.prog.output,
                    self.consts_at,
                    row,
                    0,
                    0,
                    0,
                ];
                words.extend(u32s(&xa));
                let u = c.uniform(&words);
                let mut enc = c.encoder();
                c.pass(
                    &mut enc,
                    &c.ext.lines,
                    &[
                        (1, self.progb.as_entire_binding()),
                        (2, self.cols[self.cur].as_entire_binding()),
                        (3, wb.as_entire_binding()),
                        (4, out.as_entire_binding()),
                        (5, u.as_entire_binding()),
                    ],
                    (x, y),
                );
                let raw = c.submit_read(enc, &out, 0, (threads * 24) as u64);
                for (t, v) in raw.chunks_exact(24).enumerate() {
                    let l: [u64; 3] = core::array::from_fn(|q| {
                        u64::from_le_bytes(v[8 * q..8 * q + 8].try_into().expect("8"))
                    });
                    sums[t % nx] += to_fp3(l);
                }
            }
            sums.into_iter().map(from_fp3).collect()
        })
    }
    fn fold(&mut self, alpha: Limbs) {
        let half = self.len / 2;
        self.w.with_ctx(|c| {
            let (x, y, row) = grid(self.ncols * half);
            let mut words = u32s(&[alpha[0], alpha[1], alpha[2], 0]);
            words.extend([self.ncols as u32, self.stride as u32, half as u32, row]);
            let u = c.uniform(&words);
            let mut enc = c.encoder();
            c.pass(
                &mut enc,
                &c.ext.fold,
                &[
                    (1, self.cols[self.cur].as_entire_binding()),
                    (2, self.cols[1 - self.cur].as_entire_binding()),
                    (3, u.as_entire_binding()),
                ],
                (x, y),
            );
            c.queue.submit([enc.finish()]);
        });
        self.cur = 1 - self.cur;
        self.len = half;
    }
    fn columns(&mut self) -> Vec<Limbs> {
        self.w.with_ctx(|c| {
            let bytes = (self.ncols * self.len * 24) as u64;
            let all = c.empty(bytes);
            let mut enc = c.encoder();
            for col in 0..self.ncols {
                enc.copy_buffer_to_buffer(
                    &self.cols[self.cur],
                    (col * self.stride * 24) as u64,
                    &all,
                    (col * self.len * 24) as u64,
                    (self.len * 24) as u64,
                );
            }
            let raw = c.submit_read(enc, &all, 0, bytes);
            raw.chunks_exact(24)
                .map(|v| {
                    core::array::from_fn(|q| {
                        u64::from_le_bytes(v[8 * q..8 * q + 8].try_into().expect("8"))
                    })
                })
                .collect()
        })
    }
    fn firsts(&mut self) -> Vec<Limbs> {
        self.w.with_ctx(|c| {
            let all = c.empty((self.ncols * 24) as u64);
            let mut enc = c.encoder();
            for col in 0..self.ncols {
                enc.copy_buffer_to_buffer(
                    &self.cols[self.cur],
                    (col * self.stride * 24) as u64,
                    &all,
                    (col * 24) as u64,
                    24,
                );
            }
            let raw = c.submit_read(enc, &all, 0, (self.ncols * 24) as u64);
            raw.chunks_exact(24)
                .map(|v| {
                    core::array::from_fn(|q| {
                        u64::from_le_bytes(v[8 * q..8 * q + 8].try_into().expect("8"))
                    })
                })
                .collect()
        })
    }
}
