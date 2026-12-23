//! WebGPU device-resident paths: line sessions (zerocheck columns stay on
//! the device), coset NTTs with a workgroup-memory block of stages,
//! streamed Reed–Solomon leaves, Merkle levels. WGSL in
//! [`crate::wgsl2`]; at most four storage buffers per kernel.

use cyber_lens_rspcs::backend::{CosetLeaves, LineSession};
use cyber_lens_rspcs::program::{Limbs, Program, from_fp3, to_fp3};
use nebu::Fp3;
use wgpu::util::DeviceExt;

/// Invocations per workgroup of the 64-wide kernels.
const WG: u32 = 64;
/// Workgroups along x before a dispatch wraps into y.
const ROW: u32 = 1 << 15;
/// Leaves per coset-leaves submission.
const LEAF_CHUNK: usize = 1 << 14;
/// Nodes per Merkle-level submission.
const NODE_CHUNK: usize = 1 << 16;

/// Stages fused in workgroup memory (512 elements, 256 invocations).
const BLOCK_LOG: u32 = 9;

pub struct Ext {
    lines: wgpu::ComputePipeline,
    fold: wgpu::ComputePipeline,
    scatter: wgpu::ComputePipeline,
    stage: wgpu::ComputePipeline,
    block: wgpu::ComputePipeline,
    leaves: wgpu::ComputePipeline,
    level: wgpu::ComputePipeline,
}

fn pipe(device: &wgpu::Device, src: &str, entry: &str) -> wgpu::ComputePipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(entry),
        source: wgpu::ShaderSource::Wgsl(src.into()),
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(entry),
        layout: None,
        module: &module,
        entry_point: Some(entry),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    })
}

impl Ext {
    pub fn new(device: &wgpu::Device) -> Self {
        let ntt = crate::wgsl2::ntt();
        Self {
            lines: pipe(device, &crate::wgsl2::lines_session(), "prog_lines_s"),
            fold: pipe(device, &crate::wgsl2::fold_cols(), "fold_cols"),
            scatter: pipe(device, &ntt, "ntt_scatter"),
            stage: pipe(device, &ntt, "ntt_stage"),
            block: pipe(device, &ntt, "ntt_block"),
            leaves: pipe(device, &crate::wgsl2::coset_leaves(), "coset_leaves"),
            level: pipe(device, &crate::wgsl2::merkle_level(), "merkle_level"),
        }
    }
}

/// The device, queue and hemera constants an operation runs with.
pub struct Ctx<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub consts: &'a wgpu::Buffer,
    pub ext: &'a Ext,
    /// Largest storage binding, bytes.
    pub max_storage: u64,
}

fn u32s(v: &[u64]) -> Vec<u32> {
    v.iter()
        .flat_map(|&x| [x as u32, (x >> 32) as u32])
        .collect()
}
fn bytes(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}
fn limbs_bytes(v: &[u64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// `(x, y)` workgroups and the row stride in invocations for `n` items.
fn grid(n: usize) -> (u32, u32, u32) {
    let groups = (n as u32).div_ceil(WG).max(1);
    let x = groups.min(ROW);
    (x, groups.div_ceil(x), x * WG)
}

impl Ctx<'_> {
    fn storage(&self, data: &[u8], rw: bool) -> wgpu::Buffer {
        let mut usage = wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST;
        if !rw {
            usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
        }
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: if data.is_empty() { &[0u8; 16] } else { data },
                usage,
            })
    }
    fn empty(&self, size: u64) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: size.max(16),
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }
    fn uniform(&self, words: &[u32]) -> wgpu::Buffer {
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: &bytes(words),
                usage: wgpu::BufferUsages::UNIFORM,
            })
    }
    fn pass(
        &self,
        enc: &mut wgpu::CommandEncoder,
        p: &wgpu::ComputePipeline,
        entries: &[(u32, wgpu::BindingResource<'_>)],
        groups: (u32, u32),
    ) {
        let entries: Vec<wgpu::BindGroupEntry<'_>> = entries
            .iter()
            .map(|(b, r)| wgpu::BindGroupEntry {
                binding: *b,
                resource: r.clone(),
            })
            .collect();
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &p.get_bind_group_layout(0),
            entries: &entries,
        });
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: None,
            timestamp_writes: None,
        });
        pass.set_pipeline(p);
        pass.set_bind_group(0, &bg, &[]);
        pass.dispatch_workgroups(groups.0, groups.1, 1);
    }
    /// Submit `enc` with a copy of `src[offset..offset + size]` into a
    /// mappable buffer, without waiting.
    fn submit_copy(
        &self,
        mut enc: wgpu::CommandEncoder,
        src: &wgpu::Buffer,
        offset: u64,
        size: u64,
    ) -> wgpu::Buffer {
        let read = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: size.max(16),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        enc.copy_buffer_to_buffer(src, offset, &read, 0, size);
        self.queue.submit([enc.finish()]);
        read
    }

    /// The bytes of a submitted copy, awaited without blocking: the map
    /// callback wakes the task (a browser runs it from its event loop;
    /// natively the future polls the device without waiting).
    pub async fn read_async(&self, read: wgpu::Buffer, size: u64) -> Vec<u8> {
        let state = std::sync::Arc::new(std::sync::Mutex::new(MapState::default()));
        let st = state.clone();
        read.slice(..size).map_async(wgpu::MapMode::Read, move |r| {
            let mut g = st.lock().unwrap_or_else(|e| e.into_inner());
            g.done = Some(r.is_ok());
            if let Some(w) = g.waker.take() {
                w.wake();
            }
        });
        MapFuture {
            state,
            device: self.device.clone(),
        }
        .await;
        let out = read.slice(..size).get_mapped_range().to_vec();
        read.unmap();
        out
    }

    fn submit_read(
        &self,
        mut enc: wgpu::CommandEncoder,
        src: &wgpu::Buffer,
        offset: u64,
        size: u64,
    ) -> Vec<u8> {
        let read = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: size.max(16),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        enc.copy_buffer_to_buffer(src, offset, &read, 0, size);
        self.queue.submit([enc.finish()]);
        let slice = read.slice(..size);
        slice.map_async(wgpu::MapMode::Read, |r| r.expect("webgpu: map"));
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("webgpu: poll");
        let out = slice.get_mapped_range().to_vec();
        read.unmap();
        out
    }
    fn encoder(&self) -> wgpu::CommandEncoder {
        self.device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None })
    }
    fn binding<'b>(buf: &'b wgpu::Buffer, offset: u64, size: u64) -> wgpu::BindingResource<'b> {
        wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: buf,
            offset,
            size: core::num::NonZeroU64::new(size),
        })
    }

    /// Coset NTTs of `cosets` shifts, `2^log_n` long, in `data` from
    /// `off` (bytes): coset powers and bit reversal from `coef` at
    /// `coef_off`, a workgroup-memory block of stages, then single stages.
    #[allow(clippy::too_many_arguments)]
    fn ntt(
        &self,
        enc: &mut wgpu::CommandEncoder,
        coef: &wgpu::Buffer,
        coef_off: u64,
        data: &wgpu::Buffer,
        off: u64,
        shifts: &wgpu::Buffer,
        tw: &wgpu::Buffer,
        log_n: u32,
        cosets: usize,
    ) {
        let n = 1usize << log_n;
        let total = n * cosets;
        let (x, y, row) = grid(total);
        let u = self.uniform(&[log_n, 0, cosets as u32, row]);
        self.pass(
            enc,
            &self.ext.scatter,
            &[
                (1, Self::binding(coef, coef_off, (n * 8) as u64)),
                (2, Self::binding(data, off, (total * 8) as u64)),
                (3, shifts.as_entire_binding()),
                (4, u.as_entire_binding()),
            ],
            (x, y),
        );
        let fused = log_n.min(BLOCK_LOG);
        if fused >= 1 {
            let blocks = (total >> fused) as u32;
            let bx = blocks.min(ROW);
            let u = self.uniform(&[log_n, fused, cosets as u32, bx]);
            self.pass(
                enc,
                &self.ext.block,
                &[
                    (2, Self::binding(data, off, (total * 8) as u64)),
                    (4, u.as_entire_binding()),
                    (5, tw.as_entire_binding()),
                ],
                (bx, blocks.div_ceil(bx)),
            );
        }
        let (x, y, row) = grid(total / 2);
        for st in fused..log_n {
            let u = self.uniform(&[log_n, 1 << st, cosets as u32, row]);
            self.pass(
                enc,
                &self.ext.stage,
                &[
                    (2, Self::binding(data, off, (total * 8) as u64)),
                    (4, u.as_entire_binding()),
                    (5, tw.as_entire_binding()),
                ],
                (x, y),
            );
        }
    }
}

#[derive(Default)]
struct MapState {
    done: Option<bool>,
    waker: Option<core::task::Waker>,
}

struct MapFuture {
    state: std::sync::Arc<std::sync::Mutex<MapState>>,
    device: wgpu::Device,
}

impl core::future::Future for MapFuture {
    type Output = ();
    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<()> {
        // natively nothing else drives the device: poll it, never block
        let _ = self.device.poll(wgpu::PollType::Poll);
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match g.done {
            Some(true) => core::task::Poll::Ready(()),
            Some(false) => panic!("webgpu: buffer map failed"),
            None => {
                g.waker = Some(cx.waker().clone());
                // natively, ask to be polled again (the map completes on a device poll)
                #[cfg(not(target_arch = "wasm32"))]
                cx.waker().wake_by_ref();
                core::task::Poll::Pending
            }
        }
    }
}

mod ntt;
mod session;
mod tree;

pub use ntt::{coset_ntt, coset_ntt_async};
pub use session::session;
pub use tree::{coset_leaves, merkle_levels, merkle_levels_async};
