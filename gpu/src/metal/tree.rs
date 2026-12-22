//! Merkle levels and hemera byte trees on the GPU.

use super::*;

#[repr(C)]
#[derive(Clone, Copy)]
struct LevelParams {
    count: u32,
    arity: u32,
    tag: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ByteLeafParams {
    leaves: u32,
    width: u32,
    limbs: u32,
    bytes: u32,
    flags: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NodeParams {
    count: u32,
    flags: u32,
}

/// hemera tree flags (`hemera/rs/src/tree.rs`)
const FLAG_ROOT: u32 = 1;
const FLAG_PARENT: u32 = 2;
const FLAG_CHUNK: u32 = 4;

impl Metal {
    pub(super) fn gpu_merkle_levels(
        &self,
        leaves: &[[u64; 4]],
        arities: &[usize],
        tag: u64,
    ) -> Option<Vec<Vec<[u64; 4]>>> {
        if leaves.len() < MIN_BATCH || arities.iter().any(|&a| a != 2 && a != 4) {
            return None;
        }
        // every level in one buffer: leaves, then each level in turn
        let mut counts = Vec::with_capacity(arities.len());
        let mut c = leaves.len();
        for &a in arities {
            c /= a;
            counts.push(c);
        }
        let total: usize = leaves.len() + counts.iter().sum::<usize>();
        let g = self.lock();
        let buf = g.gpu.buffer(total * 32).ok()?;
        write(&buf, leaves);
        aruminium::autorelease_pool(|| {
            let cmd = g.queue.commands().expect("metal: commands");
            let enc = cmd.encoder().expect("metal: encoder");
            g.level.bind(&enc);
            let w = g.level.thread_execution_width().max(1);
            let grp = ((g.level.max_total_threads_per_threadgroup() / w).max(1) * w).min(256);
            let mut src = 0usize;
            let mut dst = leaves.len();
            for (&a, &n) in arities.iter().zip(&counts) {
                let p = LevelParams {
                    count: n as u32,
                    arity: a as u32,
                    tag,
                };
                enc.bind_buffer(&buf, src * 32, 0);
                enc.bind_buffer(&buf, dst * 32, 1);
                enc.push(bytes_of(&p), 2);
                enc.launch((n.div_ceil(self.k), 1, 1), (grp, 1, 1));
                src = dst;
                dst += n;
            }
            enc.finish();
            cmd.submit();
            cmd.wait();
            if let Some(e) = cmd.error() {
                panic!("metal merkle levels: {e}");
            }
        });
        let mut all = vec![[0u64; 4]; total];
        read(&buf, &mut all);
        let mut out = Vec::with_capacity(counts.len());
        let mut at = leaves.len();
        for &n in &counts {
            out.push(all[at..at + n].to_vec());
            at += n;
        }
        Some(out)
    }

    pub(super) fn gpu_byte_tree(&self, job: &ByteTree<'_>) -> Option<Vec<Vec<[u64; 4]>>> {
        let n = job.leaves;
        let bytes = job.width * job.limbs * 8;
        if n < MIN_BATCH
            || !n.is_power_of_two()
            || job.symbols.len() != n * job.width * job.limbs
            || bytes > u32::MAX as usize
        {
            return None;
        }
        let mut g = self.lock();
        let (need_s, need_d) = (job.symbols.len() * 8, 2 * n * 32);
        if g.tree_bufs
            .as_ref()
            .is_none_or(|(a, b)| a.size() < need_s || b.size() < need_d)
        {
            g.tree_bufs = None;
            let a = g.gpu.buffer(need_s.next_power_of_two()).ok()?;
            let b = g.gpu.buffer(need_d.next_power_of_two()).ok()?;
            g.tree_bufs = Some((a, b));
        }
        let inner = &*g;
        let (sb, db) = inner.tree_bufs.as_ref().expect("tree buffers");
        write(sb, job.symbols);
        let mut counts = vec![n];
        while *counts.last().expect("leaves") > 1 {
            counts.push(counts.last().expect("level") / 2);
        }
        let launch = |enc: &aruminium::Encoder, pipe: &Pipeline, threads: usize| {
            let w = pipe.thread_execution_width().max(1);
            let grp = ((pipe.max_total_threads_per_threadgroup() / w).max(1) * w).min(256);
            enc.launch((threads, 1, 1), (grp, 1, 1));
        };
        let failed = aruminium::autorelease_pool(|| {
            let cmd = inner.queue.commands().expect("metal: commands");
            let enc = cmd.encoder().expect("metal: encoder");
            inner.byte_leaves.bind(&enc);
            let p = ByteLeafParams {
                leaves: n as u32,
                width: job.width as u32,
                limbs: job.limbs as u32,
                bytes: bytes as u32,
                flags: FLAG_CHUNK,
                pad: 0,
            };
            enc.bind_buffer(sb, 0, 0);
            enc.bind_buffer(db, 0, 1);
            enc.push(bytes_of(&p), 2);
            launch(&enc, &inner.byte_leaves, n);
            inner.tree_nodes.bind(&enc);
            let mut src = 0usize;
            for &c in &counts[1..] {
                let dst = src + 2 * c;
                let p = NodeParams {
                    count: c as u32,
                    flags: FLAG_PARENT | if c == 1 { FLAG_ROOT } else { 0 },
                };
                enc.bind_buffer(db, src * 32, 0);
                enc.bind_buffer(db, dst * 32, 1);
                enc.push(bytes_of(&p), 2);
                launch(&enc, &inner.tree_nodes, c);
                src = dst;
            }
            enc.finish();
            cmd.submit();
            cmd.wait();
            cmd.error()
        });
        if let Some(e) = failed {
            panic!("metal byte tree: {e}");
        }
        let mut all = vec![[0u64; 4]; 2 * n - 1];
        read(db, &mut all);
        let mut levels = Vec::with_capacity(counts.len());
        let mut at = 0;
        for &c in &counts {
            levels.push(all[at..at + c].to_vec());
            at += c;
        }
        Some(levels)
    }
}
