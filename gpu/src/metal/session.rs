//! Line sessions and line sums on the GPU: a program over shared columns.

use super::*;

#[repr(C)]
#[derive(Clone, Copy)]
struct FoldParams {
    alpha: [u64; 3],
    ncols: u32,
    stride: u32,
    half: u32,
    pad: u32,
}

/// A line session on the GPU: the columns stay in two shared buffers
/// (ping-pong across folds), the program in two more.
pub struct MetalSession<'a> {
    m: &'a Metal,
    prog: &'a Program,
    ops: Buffer,
    consts: Buffer,
    cols: [Buffer; 2],
    cur: usize,
    ncols: usize,
    stride: usize,
    len: usize,
}

impl LineSession for MetalSession<'_> {
    fn sums(&mut self, weights: &[Limbs], xs: &[u64]) -> Vec<Limbs> {
        let pairs = self.len / 2;
        assert_eq!(weights.len(), pairs, "weights");
        let g = self.m.lock();
        let wb = g.gpu.buffer((pairs * 24).max(16)).expect("metal: weights");
        write(&wb, weights);
        let nx = xs.len();
        assert!(nx <= 16 && nx > 0);
        let per = (LINE_DISPATCH / nx).max(1);
        let outb = g
            .gpu
            .buffer(per.min(pairs) * nx * 24)
            .expect("metal: line sums");
        let mut xa = [0u64; 16];
        xa[..nx].copy_from_slice(xs);
        let mut sums = vec![Fp3::ZERO; nx];
        let mut part = vec![[0u64; 3]; per.min(pairs) * nx];
        for first in (0..pairs).step_by(per) {
            let n = per.min(pairs - first);
            let threads = n * nx;
            let p = LineParams {
                nops: self.prog.ops.len() as u32,
                ncols: self.ncols as u32,
                len: self.stride as u32,
                nx: nx as u32,
                threads: threads as u32,
                first: first as u32,
                output: self.prog.output,
                pad: 0,
                xs: xa,
            };
            run(
                &g,
                &g.lines,
                &[
                    (&self.ops, 0),
                    (&self.consts, 1),
                    (&self.cols[self.cur], 2),
                    (&wb, 3),
                    (&outb, 4),
                ],
                Some((bytes_of(&p), 5)),
                threads,
            )
            .expect("metal line sums");
            read(&outb, &mut part[..threads]);
            for (t, v) in part[..threads].iter().enumerate() {
                sums[t % nx] += to_fp3(*v);
            }
        }
        sums.into_iter().map(from_fp3).collect()
    }
    fn fold(&mut self, alpha: Limbs) {
        let half = self.len / 2;
        let g = self.m.lock();
        let p = FoldParams {
            alpha,
            ncols: self.ncols as u32,
            stride: self.stride as u32,
            half: half as u32,
            pad: 0,
        };
        let (src, dst) = (&self.cols[self.cur], &self.cols[1 - self.cur]);
        run(
            &g,
            &g.fold,
            &[(src, 0), (dst, 1)],
            Some((bytes_of(&p), 2)),
            self.ncols * half,
        )
        .expect("metal fold");
        self.cur = 1 - self.cur;
        self.len = half;
    }
    fn columns(&mut self) -> Vec<Limbs> {
        let _g = self.m.lock();
        let base = self.cols[self.cur].contents_ptr() as *const [u64; 3];
        let mut out = Vec::with_capacity(self.ncols * self.len);
        for c in 0..self.ncols {
            // SAFETY: column `c` holds `stride ≥ len` limb triples from
            // `c·stride`; no GPU work in flight (every submit is waited for)
            out.extend_from_slice(unsafe {
                core::slice::from_raw_parts(base.add(c * self.stride), self.len)
            });
        }
        out
    }
    fn firsts(&mut self) -> Vec<Limbs> {
        let _g = self.m.lock();
        let base = self.cols[self.cur].contents_ptr() as *const u64;
        (0..self.ncols)
            .map(|c| {
                // SAFETY: the buffer holds `ncols·stride` limbs triples; no GPU work in flight
                unsafe { core::array::from_fn(|q| *base.add(3 * c * self.stride + q)) }
            })
            .collect()
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LineParams {
    nops: u32,
    ncols: u32,
    len: u32,
    nx: u32,
    threads: u32,
    first: u32,
    output: u32,
    pad: u32,
    xs: [u64; 16],
}

/// Registers a program may use on the device (`MAXREGS` in the kernel).
pub const MAX_REGS: u32 = 160;
/// Threads per line-sum dispatch.
const LINE_DISPATCH: usize = 1 << 16;

impl Metal {
    pub(super) fn gpu_line_sums(
        &self,
        prog: &Program,
        cols: &[Limbs],
        weights: &[Limbs],
        xs: &[u64],
    ) -> Vec<Limbs> {
        let pairs = weights.len();
        if prog.regs > MAX_REGS || xs.len() > 16 || xs.is_empty() || pairs * xs.len() < MIN_BATCH {
            return Cpu.line_sums(prog, cols, weights, xs);
        }
        let len = 2 * pairs;
        assert_eq!(cols.len(), prog.inputs as usize * len, "cols");
        let g = self.lock();
        let buf = |data: &[u8]| -> Buffer {
            let b = g
                .gpu
                .buffer(data.len().max(16))
                .expect("metal: line buffer");
            write(&b, data);
            b
        };
        let ops: Vec<u32> = prog
            .ops
            .iter()
            .flat_map(|o| [o.code as u32, o.a, o.b, o.dst])
            .collect();
        let as_bytes = |v: &[u64]| -> Vec<u8> { v.iter().flat_map(|x| x.to_le_bytes()).collect() };
        let opsb = buf(&ops
            .iter()
            .flat_map(|x| x.to_le_bytes())
            .collect::<Vec<u8>>());
        let constsb = buf(&as_bytes(prog.consts.as_flattened()));
        let colsb = g
            .gpu
            .buffer((cols.len() * 24).max(16))
            .expect("metal: columns");
        write(&colsb, cols);
        let wb = buf(&as_bytes(weights.as_flattened()));
        let nx = xs.len();
        let per = (LINE_DISPATCH / nx).max(1);
        let outb = g.gpu.buffer(per * nx * 24).expect("metal: line sums");
        let mut sums = vec![Fp3::ZERO; nx];
        let mut xa = [0u64; 16];
        xa[..nx].copy_from_slice(xs);
        let mut part = vec![[0u64; 3]; per * nx];
        for first in (0..pairs).step_by(per) {
            let n = per.min(pairs - first);
            let threads = n * nx;
            let p = LineParams {
                nops: prog.ops.len() as u32,
                ncols: prog.inputs,
                len: len as u32,
                nx: nx as u32,
                threads: threads as u32,
                first: first as u32,
                output: prog.output,
                pad: 0,
                xs: xa,
            };
            run(
                &g,
                &g.lines,
                &[(&opsb, 0), (&constsb, 1), (&colsb, 2), (&wb, 3), (&outb, 4)],
                Some((bytes_of(&p), 5)),
                threads,
            )
            .expect("metal line sums");
            read(&outb, &mut part[..threads]);
            for (t, v) in part[..threads].iter().enumerate() {
                sums[t % nx] += to_fp3(*v);
            }
        }
        sums.into_iter().map(from_fp3).collect()
    }

    pub(super) fn gpu_line_session<'a>(
        &'a self,
        prog: &'a Program,
        cols: &[Limbs],
        len: usize,
    ) -> Option<Box<dyn LineSession + 'a>> {
        if prog.regs > MAX_REGS || len < 2 || cols.len() % len != 0 {
            return None;
        }
        let ncols = cols.len() / len;
        let g = self.lock();
        let ops: Vec<u8> = prog
            .ops
            .iter()
            .flat_map(|o| [o.code as u32, o.a, o.b, o.dst])
            .flat_map(|x| x.to_le_bytes())
            .collect();
        let opsb = g.gpu.buffer(ops.len().max(16)).ok()?;
        write(&opsb, &ops);
        let consts: Vec<u64> = prog.consts.as_flattened().to_vec();
        let constsb = g.gpu.buffer((consts.len() * 8).max(16)).ok()?;
        write(&constsb, &consts);
        let a = g.gpu.buffer(cols.len() * 24).ok()?;
        write(&a, cols);
        let b = g.gpu.buffer(cols.len() * 24).ok()?;
        drop(g);
        Some(Box::new(MetalSession {
            m: self,
            prog,
            ops: opsb,
            consts: constsb,
            cols: [a, b],
            cur: 0,
            ncols,
            stride: len,
            len,
        }))
    }
}
