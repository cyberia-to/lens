//! The Metal backend: hemera kernels in MSL on the Apple GPU through
//! honeycrisp's aruminium. Buffers are shared-storage (unified memory):
//! the CPU writes states where the GPU reads them, nothing crosses a bus.
//!
//! Batches below [`MIN_BATCH`] states stay on the CPU (a dispatch costs
//! ~0.2 ms); the NTT runs on the CPU backend (no Metal NTT yet).
//!
//! Start-up: the thirteen pipelines are created concurrently and cached in a
//! `MTLBinaryArchive` under `$LENS_SHADER_CACHE` (default
//! `~/Library/Caches/cyber-lens`, `off` disables), keyed by source, device,
//! OS and crate version; a build with the offline Metal compiler embeds a
//! metallib. With a cold OS shader cache the archive turns seconds of
//! back-end compilation into about a millisecond; any failure (absent,
//! corrupt or foreign archive, unwritable directory) falls back to
//! compiling, and no path changes what the kernels compute.
//! [`Metal::startup`] reports what happened; `examples/metal_cold` measures
//! it (`audit/metal-shader-cache-2026-10.md`).

use std::sync::Mutex;

use aruminium::{Buffer, Gpu, Queue};

use crate::metal_cache::Pipe as Pipeline;
pub use crate::metal_cache::{ArchiveUse, ShaderCache, Startup};

/// Compute pipelines the backend builds (the archive holds one per kernel).
pub const KERNEL_COUNT: usize = crate::metal_cache::KERNELS.len();
use cyber_lens_rspcs::backend::{Backend, ByteTree, CosetLeaves, Cpu, Inject, LineSession, State};
use cyber_lens_rspcs::program::{Limbs, Program, from_fp3, to_fp3};
use nebu::Fp3;

/// Fewer states than this run on the CPU backend.
pub const MIN_BATCH: usize = 1 << 12;
/// States per GPU thread by default. Hemera 0.4 has no shared work across
/// states (x⁷, no batched inversion), and one state a thread measured
/// fastest (`examples/hemera_bench`, `audit/hemera-0.4-2026-10.md`).
pub const PER_THREAD: usize = 1;

mod leaves;
mod mine;
mod ntt;
mod session;
mod tree;

use mine::{GrindParams, MineParams};
pub use ntt::MIN_NTT;
pub use session::{MAX_REGS, MetalSession};

struct Inner {
    gpu: Gpu,
    queue: Queue,
    permute: Pipeline,
    grind: Pipeline,
    mine: Pipeline,
    scatter: Pipeline,
    stage: Pipeline,
    block: Pipeline,
    sponge: Pipeline,
    lines: Pipeline,
    leaves: Pipeline,
    fold: Pipeline,
    level: Pipeline,
    byte_leaves: Pipeline,
    tree_nodes: Pipeline,
    /// byte-tree buffers (symbols, every level's digests), grown on demand.
    tree_bufs: Option<(Buffer, Buffer)>,
    /// coset-leaves buffers (coefficients, values, digests), grown on demand.
    leaf_bufs: Option<(Buffer, Buffer, Buffer)>,
    /// Sponge lanes and digests buffers, grown on demand.
    sponge_bufs: Option<(Buffer, Buffer)>,
    /// Twiddles `ω_{2h}^i` at `h + i` for the last coset length used.
    twiddles: Option<(u32, Buffer)>,
    /// The states buffer, grown on demand.
    states: Option<Buffer>,
    tpl: Buffer,
    found: Buffer,
    params: Buffer,
    mine_params: Buffer,
}

/// Hemera kernels on the Metal GPU.
pub struct Metal {
    inner: Mutex<Inner>,
    k: usize,
    name: String,
    startup: Startup,
}

/// How [`Metal`] builds its kernels.
#[derive(Clone, Debug)]
pub struct Options {
    /// States per GPU thread ([`PER_THREAD`]).
    pub per_thread: usize,
    /// The binary-archive cache ([`ShaderCache::from_env`]).
    pub cache: ShaderCache,
    /// Create the thirteen pipelines on parallel threads (default on;
    /// `LENS_SHADER_SERIAL=1` turns it off).
    pub concurrent: bool,
    /// Diagnostics only: an unused argument named after this text is added
    /// to every kernel, so neither the OS shader cache nor an archive has
    /// seen the source — a kernel change, for measurements
    /// (`LENS_SHADER_NONCE`). Changes no kernel output.
    pub nonce: Option<String>,
}

impl Options {
    /// Defaults, with `LENS_SHADER_CACHE`, `LENS_SHADER_SERIAL` and
    /// `LENS_SHADER_NONCE` from the environment.
    pub fn from_env() -> Self {
        Options {
            per_thread: PER_THREAD,
            cache: ShaderCache::from_env(),
            concurrent: std::env::var("LENS_SHADER_SERIAL")
                .map_or(true, |v| v.is_empty() || v == "0"),
            nonce: std::env::var("LENS_SHADER_NONCE")
                .ok()
                .filter(|v| !v.is_empty()),
        }
    }
}

// SAFETY: every Metal object lives in `inner` behind the mutex; one thread
// at a time encodes, submits and waits. Metal devices, queues, pipelines
// and shared buffers may be used from any thread.
unsafe impl Send for Metal {}
// SAFETY: as above — all access goes through the mutex.
unsafe impl Sync for Metal {}

impl core::fmt::Debug for Metal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Metal").field("device", &self.name).finish()
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SpongeParams {
    init: [u64; 16],
    rate: u32,
    blocks: u32,
    items: u32,
    pad: u32,
}

fn bytes_of<T: Copy>(v: &T) -> &[u8] {
    // SAFETY: `T` is a plain `repr(C)` value without padding-sensitive
    // invariants; the bytes are only copied into a GPU buffer.
    unsafe { core::slice::from_raw_parts((v as *const T).cast(), core::mem::size_of::<T>()) }
}

fn write<T: Copy>(buf: &Buffer, v: &[T]) {
    let n = core::mem::size_of_val(v);
    assert!(n <= buf.size());
    // SAFETY: shared buffer of at least `n` bytes, no GPU work in flight
    // (every submit is waited for under the mutex).
    unsafe { core::ptr::copy_nonoverlapping(v.as_ptr().cast::<u8>(), buf.contents_ptr(), n) }
}

fn read<T: Copy>(buf: &Buffer, out: &mut [T]) {
    let n = core::mem::size_of_val(out);
    assert!(n <= buf.size());
    // SAFETY: as in `write`; the GPU finished (waited) before the read.
    unsafe { core::ptr::copy_nonoverlapping(buf.contents_ptr(), out.as_mut_ptr().cast::<u8>(), n) }
}

impl Metal {
    /// Open the default Metal device and compile the kernels
    /// ([`PER_THREAD`] states per GPU thread), with the shader cache and
    /// diagnostics from the environment ([`Options::from_env`]).
    pub fn new() -> Result<Self, String> {
        Self::with_options(Options::from_env())
    }

    /// As [`Self::new`] with `k` states per GPU thread (`k ≥ 1`;
    /// independent states interleaved round by round).
    pub fn with_states_per_thread(k: usize) -> Result<Self, String> {
        Self::with_options(Options {
            per_thread: k,
            ..Options::from_env()
        })
    }

    /// As [`Self::new`] with explicit [`Options`].
    pub fn with_options(o: Options) -> Result<Self, String> {
        let k = o.per_thread;
        assert!(k >= 1);
        let gpu = Gpu::open().map_err(|e| format!("metal: {e:?}"))?;
        let queue = gpu
            .new_command_queue()
            .map_err(|e| format!("metal queue: {e:?}"))?;
        let mut source = crate::msl::source(k);
        if let Some(n) = &o.nonce {
            source = crate::msl::with_nonce(&source, n);
        }
        let (pipes, startup) = crate::metal_cache::build(&gpu, &source, &o.cache, o.concurrent)?;
        let [
            permute,
            grind,
            mine,
            scatter,
            stage,
            block,
            sponge,
            lines,
            leaves,
            fold,
            level,
            byte_leaves,
            tree_nodes,
        ]: [Pipeline; 13] = pipes
            .try_into()
            .map_err(|_| "metal: pipeline count".to_string())?;
        let tpl = gpu.buffer(16 * 8).map_err(|e| format!("{e:?}"))?;
        let found = gpu.buffer(4).map_err(|e| format!("{e:?}"))?;
        let params = gpu
            .buffer(core::mem::size_of::<GrindParams>())
            .map_err(|e| format!("{e:?}"))?;
        let mine_params = gpu
            .buffer(core::mem::size_of::<MineParams>())
            .map_err(|e| format!("{e:?}"))?;
        let name = gpu.name();
        Ok(Self {
            inner: Mutex::new(Inner {
                gpu,
                queue,
                permute,
                grind,
                mine,
                scatter,
                stage,
                block,
                sponge,
                lines,
                leaves,
                fold,
                level,
                byte_leaves,
                tree_nodes,
                tree_bufs: None,
                leaf_bufs: None,
                sponge_bufs: None,
                twiddles: None,
                states: None,
                tpl,
                found,
                params,
                mine_params,
            }),
            name,
            k,
            startup,
        })
    }

    /// How the kernels were obtained at construction (library source,
    /// archive use, timings).
    pub fn startup(&self) -> &Startup {
        &self.startup
    }

    /// The device's name.
    pub fn device(&self) -> &str {
        &self.name
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn run(
    inner: &Inner,
    pipe: &Pipeline,
    bufs: &[(&Buffer, usize)],
    push: Option<(&[u8], usize)>,
    threads: usize,
) -> Result<(), String> {
    aruminium::autorelease_pool(|| {
        let cmd = inner.queue.commands().map_err(|e| format!("{e:?}"))?;
        let enc = cmd.encoder().map_err(|e| format!("{e:?}"))?;
        pipe.bind(&enc);
        for &(b, i) in bufs {
            enc.bind_buffer(b, 0, i);
        }
        if let Some((d, i)) = push {
            enc.push(d, i);
        }
        let w = pipe.thread_execution_width().max(1);
        let group = (pipe.max_total_threads_per_threadgroup() / w).max(1) * w;
        enc.launch((threads, 1, 1), (group.min(256), 1, 1));
        enc.finish();
        cmd.submit();
        cmd.wait();
        match cmd.error() {
            Some(e) => Err(format!("metal command: {e}")),
            None => Ok(()),
        }
    })
}

impl Backend for Metal {
    fn name(&self) -> &'static str {
        "metal"
    }

    fn permute(&self, states: &mut [State]) {
        if states.len() < MIN_BATCH {
            return Cpu.permute(states);
        }
        let mut g = self.lock();
        let bytes = core::mem::size_of_val(states);
        if g.states.as_ref().is_none_or(|b| b.size() < bytes) {
            g.states = None;
            g.states = Some(
                g.gpu
                    .buffer(bytes.next_power_of_two())
                    .expect("metal: states buffer"),
            );
        }
        let inner = &*g;
        let buf = inner.states.as_ref().expect("states buffer");
        write(buf, states);
        let n = states.len() as u32;
        run(
            inner,
            &inner.permute,
            &[(buf, 0)],
            Some((bytes_of(&n), 1)),
            states.len().div_ceil(self.k),
        )
        .expect("metal permute");
        read(buf, states);
    }

    fn sponge(&self, init: &State, rate: usize, blocks: usize, lanes: &[u64]) -> Vec<[u64; 4]> {
        let per = rate * blocks;
        assert!((1..=16).contains(&rate) && blocks >= 1 && lanes.len() % per == 0);
        let items = lanes.len() / per;
        if items < MIN_BATCH {
            return Cpu.sponge(init, rate, blocks, lanes);
        }
        let mut g = self.lock();
        let (need_in, need_out) = (lanes.len() * 8, items * 32);
        if g.sponge_bufs
            .as_ref()
            .is_none_or(|(i, o)| i.size() < need_in || o.size() < need_out)
        {
            g.sponge_bufs = None;
            let i = g
                .gpu
                .buffer(need_in.next_power_of_two())
                .expect("metal: sponge lanes");
            let o = g
                .gpu
                .buffer(need_out.next_power_of_two())
                .expect("metal: sponge digests");
            g.sponge_bufs = Some((i, o));
        }
        let inner = &*g;
        let (inb, outb) = inner.sponge_bufs.as_ref().expect("sponge buffers");
        write(inb, lanes);
        let p = SpongeParams {
            init: *init,
            rate: rate as u32,
            blocks: blocks as u32,
            items: items as u32,
            pad: 0,
        };
        run(
            inner,
            &inner.sponge,
            &[(inb, 0), (outb, 1)],
            Some((bytes_of(&p), 2)),
            items.div_ceil(self.k),
        )
        .expect("metal sponge");
        let mut out = vec![[0u64; 4]; items];
        read(outb, &mut out);
        out
    }

    fn line_sums(
        &self,
        prog: &Program,
        cols: &[Limbs],
        weights: &[Limbs],
        xs: &[u64],
    ) -> Vec<Limbs> {
        self.gpu_line_sums(prog, cols, weights, xs)
    }

    fn line_session<'a>(
        &'a self,
        prog: &'a Program,
        cols: &[Limbs],
        len: usize,
    ) -> Option<Box<dyn LineSession + 'a>> {
        self.gpu_line_session(prog, cols, len)
    }

    fn merkle_levels(
        &self,
        leaves: &[[u64; 4]],
        arities: &[usize],
        tag: u64,
    ) -> Option<Vec<Vec<[u64; 4]>>> {
        self.gpu_merkle_levels(leaves, arities, tag)
    }

    fn byte_tree(&self, job: &ByteTree<'_>) -> Option<Vec<Vec<[u64; 4]>>> {
        self.gpu_byte_tree(job)
    }

    fn coset_leaves(
        &self,
        job: &CosetLeaves<'_>,
        cosets: core::ops::Range<usize>,
    ) -> Option<Vec<[u64; 4]>> {
        self.leaves_of(job, cosets, None)
    }

    fn coset_leaves_kept(
        &self,
        job: &CosetLeaves<'_>,
        cosets: core::ops::Range<usize>,
        values: &mut [u64],
    ) -> Option<Vec<[u64; 4]>> {
        self.leaves_of(job, cosets, Some(values))
    }

    fn coset_ntt(&self, coeffs: &[u64], shifts: &[u64]) -> Vec<Vec<u64>> {
        self.gpu_coset_ntt(coeffs, shifts)
    }

    fn grind(&self, template: &State, inject: Inject, bits: u32) -> u64 {
        self.gpu_grind(template, inject, bits)
    }
}
