//! The WebGPU backend: hemera kernels in WGSL through wgpu (Metal, Vulkan,
//! DX12 or GL natively; the browser's WebGPU on wasm32). Readback waits on
//! the device, so the backend runs where a thread may block — native
//! targets and browser workers with a blocking poll; on the browser main
//! thread construction fails and the CPU backend proves.
//!
//! Batches below [`MIN_BATCH`] states stay on the CPU; the NTT runs on the
//! CPU backend (no WGSL NTT yet).

use std::sync::Mutex;

use cyber_lens_rspcs::backend::{Backend, Cpu, Inject, State};
use cyber_lens_rspcs::program::{Limbs, Program, from_fp3, to_fp3};
use nebu::Fp3;
use wgpu::util::DeviceExt;

/// Fewer states than this run on the CPU backend.
pub const MIN_BATCH: usize = 1 << 12;
/// Invocations per workgroup (the kernels' `@workgroup_size`).
const WG: u32 = 64;
/// Workgroups along x before a dispatch wraps into y.
const ROW_GROUPS: u32 = 1 << 15;

mod hash;
mod lines;
mod mine;

struct Inner {
    device: wgpu::Device,
    queue: wgpu::Queue,
    consts: wgpu::Buffer,
    permute: wgpu::ComputePipeline,
    grind: wgpu::ComputePipeline,
    mine: wgpu::ComputePipeline,
    sponge: wgpu::ComputePipeline,
    ext: crate::webgpu2::Ext,
    /// Largest storage binding, bytes (uncapped).
    max_storage: u64,
    lines: wgpu::ComputePipeline,
    /// Largest storage binding, bytes.
    max_binding: u64,
    /// Largest states buffer the device binds, in states.
    max_states: usize,
}

/// Hemera kernels on a WebGPU adapter.
pub struct WebGpu {
    inner: Mutex<Inner>,
    adapter: String,
}

impl core::fmt::Debug for WebGpu {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("WebGpu")
            .field("adapter", &self.adapter)
            .finish()
    }
}

fn layout_entry(binding: u32, ty: wgpu::BufferBindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn u32s(v: &[u64]) -> Vec<u32> {
    v.iter()
        .flat_map(|&x| [x as u32, (x >> 32) as u32])
        .collect()
}

fn bytes(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// `(x, y)` workgroups and the row stride in invocations for `n` items.
fn grid(n: usize) -> (u32, u32, u32) {
    let groups = (n as u32).div_ceil(WG);
    let x = groups.min(ROW_GROUPS);
    (x, groups.div_ceil(x), x * WG)
}

impl WebGpu {
    /// The first high-performance adapter with compute shaders.
    pub fn new() -> Result<Self, String> {
        pollster::block_on(Self::new_async())
    }

    pub async fn new_async() -> Result<Self, String> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
            })
            .await
            .map_err(|e| format!("webgpu adapter: {e}"))?;
        if !adapter
            .get_downlevel_capabilities()
            .flags
            .contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
        {
            return Err("webgpu: adapter without compute shaders".into());
        }
        let info = adapter.get_info();
        let limits = adapter.limits();
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("lens gpu"),
                required_features: wgpu::Features::empty(),
                required_limits: limits.clone(),
                ..Default::default()
            })
            .await
            .map_err(|e| format!("webgpu device: {e}"))?;
        let mut k = crate::consts::round_constants().to_vec();
        k.extend(crate::consts::diag());
        let consts = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("hemera constants"),
            contents: &bytes(&u32s(&k)),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let bgl = |second: wgpu::BufferBindingType| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: None,
                entries: &[
                    layout_entry(0, wgpu::BufferBindingType::Storage { read_only: true }),
                    layout_entry(1, second),
                    layout_entry(2, wgpu::BufferBindingType::Uniform),
                ],
            })
        };
        let rw = wgpu::BufferBindingType::Storage { read_only: false };
        let pipeline = |src: &str, entry: &str| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(entry),
                source: wgpu::ShaderSource::Wgsl(src.into()),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[&bgl(rw)],
                immediate_size: 0,
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            })
        };
        let permute = pipeline(crate::wgsl::SOURCE, "hemera_permute");
        let grind = pipeline(&crate::wgsl::grind_source(), "hemera_grind");
        let mine = pipeline(&crate::wgsl::mine_source(), "hemera_mine");
        let auto = |src: String, entry: &str| {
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
        };
        let lines = auto(crate::wgsl::lines_source(), "prog_lines");
        let sponge = {
            let src = crate::wgsl::sponge_source();
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("hemera_sponge"),
                source: wgpu::ShaderSource::Wgsl(src.into()),
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("hemera_sponge"),
                layout: None,
                module: &module,
                entry_point: Some("hemera_sponge"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            })
        };
        let ext = crate::webgpu2::Ext::new(&device);
        let max_storage =
            (limits.max_storage_buffer_binding_size as u64).min(limits.max_buffer_size);
        let max_bytes = (limits.max_storage_buffer_binding_size as u64)
            .min(limits.max_buffer_size)
            .min(1 << 28);
        let max_states = (max_bytes / 128) as usize;
        Ok(Self {
            inner: Mutex::new(Inner {
                device,
                queue,
                consts,
                permute,
                grind,
                mine,
                sponge,
                ext,
                max_storage,
                lines,
                max_binding: max_bytes,
                max_states,
            }),
            adapter: format!("{} ({:?})", info.name, info.backend),
        })
    }

    /// The adapter's name and native API.
    pub fn adapter(&self) -> &str {
        &self.adapter
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// [`Backend::coset_ntt`] without blocking (browsers): awaits the
    /// readback.
    pub async fn coset_ntt_async(&self, coeffs: &[u64], shifts: &[u64]) -> Option<Vec<Vec<u64>>> {
        let g = self.lock();
        let c = crate::webgpu2::Ctx {
            device: &g.device,
            queue: &g.queue,
            consts: &g.consts,
            ext: &g.ext,
            max_storage: g.max_storage,
        };
        crate::webgpu2::coset_ntt_async(&c, coeffs, shifts).await
    }

    /// [`Backend::merkle_levels`] without blocking (browsers).
    pub async fn merkle_levels_async(
        &self,
        leaves: &[[u64; 4]],
        arities: &[usize],
        tag: u64,
    ) -> Option<Vec<Vec<[u64; 4]>>> {
        let g = self.lock();
        let c = crate::webgpu2::Ctx {
            device: &g.device,
            queue: &g.queue,
            consts: &g.consts,
            ext: &g.ext,
            max_storage: g.max_storage,
        };
        crate::webgpu2::merkle_levels_async(&c, leaves, arities, tag).await
    }

    /// Run `f` with the device context (the backend locked).
    pub(crate) fn with_ctx<R>(&self, f: impl FnOnce(&crate::webgpu2::Ctx<'_>) -> R) -> R {
        let g = self.lock();
        let c = crate::webgpu2::Ctx {
            device: &g.device,
            queue: &g.queue,
            consts: &g.consts,
            ext: &g.ext,
            max_storage: g.max_storage,
        };
        f(&c)
    }
}

impl Inner {
    fn run(
        &self,
        pipe: &wgpu::ComputePipeline,
        io: &wgpu::Buffer,
        params: &[u8],
        n: usize,
        read: &wgpu::Buffer,
    ) -> Vec<u8> {
        let ub = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: params,
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.consts.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: io.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: ub.as_entire_binding(),
                },
            ],
        });
        let (x, y, _) = grid(n);
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: None,
                timestamp_writes: None,
            });
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(x, y, 1);
        }
        enc.copy_buffer_to_buffer(io, 0, read, 0, io.size());
        self.queue.submit([enc.finish()]);
        let slice = read.slice(..);
        slice.map_async(wgpu::MapMode::Read, |r| r.expect("webgpu: map"));
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("webgpu: poll");
        let out = slice.get_mapped_range().to_vec();
        read.unmap();
        out
    }
}

impl Backend for WebGpu {
    fn name(&self) -> &'static str {
        "webgpu"
    }

    fn permute(&self, states: &mut [State]) {
        self.gpu_permute(states)
    }

    fn sponge(&self, init: &State, rate: usize, blocks: usize, lanes: &[u64]) -> Vec<[u64; 4]> {
        self.gpu_sponge(init, rate, blocks, lanes)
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
    ) -> Option<Box<dyn cyber_lens_rspcs::backend::LineSession + 'a>> {
        let s = self.with_ctx(|c| crate::webgpu2::session(c, self, prog, cols, len))?;
        Some(Box::new(s))
    }

    fn coset_leaves(
        &self,
        job: &cyber_lens_rspcs::backend::CosetLeaves<'_>,
        cosets: core::ops::Range<usize>,
    ) -> Option<Vec<[u64; 4]>> {
        self.with_ctx(|c| crate::webgpu2::coset_leaves(c, job, cosets, None))
    }
    fn coset_leaves_kept(
        &self,
        job: &cyber_lens_rspcs::backend::CosetLeaves<'_>,
        cosets: core::ops::Range<usize>,
        values: &mut [u64],
    ) -> Option<Vec<[u64; 4]>> {
        self.with_ctx(|c| crate::webgpu2::coset_leaves(c, job, cosets, Some(values)))
    }

    fn merkle_levels(
        &self,
        leaves: &[[u64; 4]],
        arities: &[usize],
        tag: u64,
    ) -> Option<Vec<Vec<[u64; 4]>>> {
        self.with_ctx(|c| crate::webgpu2::merkle_levels(c, leaves, arities, tag))
    }

    fn coset_ntt(&self, coeffs: &[u64], shifts: &[u64]) -> Vec<Vec<u64>> {
        if coeffs.len() < 1 << 12 || shifts.is_empty() {
            return Cpu.coset_ntt(coeffs, shifts);
        }
        self.with_ctx(|c| crate::webgpu2::coset_ntt(c, coeffs, shifts))
            .unwrap_or_else(|| Cpu.coset_ntt(coeffs, shifts))
    }

    fn grind(&self, template: &State, inject: Inject, bits: u32) -> u64 {
        self.gpu_grind(template, inject, bits)
    }
}
