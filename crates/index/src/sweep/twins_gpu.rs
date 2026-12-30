//! `V301`'s pair screen on a dedicated graphics card, behind the `gpu-twins`
//! feature.
//!
//! The card only screens: it names the pairs whose f32 dot product over unit
//! vectors comes close to the threshold, and the caller scores each
//! of those with [`super::twins::cosine`]. So a run on the card reports what a
//! run on the processor reports. No dedicated card, a set the card cannot hold
//! or any GPU error sends the caller back to the processor.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use wgpu::util::DeviceExt;

use super::twins::{SCREEN_SLACK, push_unit};

/// Under this many vectors the processor is done in about a second, so the
/// card is not asked.
pub const MIN_VECTORS: usize = 2000;
/// Rows and columns of one dispatch. A tile holds every pair it can find, so
/// the hit buffer never overflows.
const ROWS: u32 = 1024;
const COLS: u32 = 8192;

const SHADER: &str = r#"
struct Tile { row0: u32, rows: u32, col0: u32, cols: u32, words: u32, floor: f32, pad0: u32, pad1: u32 }
@group(0) @binding(0) var<storage, read> v: array<vec4<f32>>;
@group(0) @binding(1) var<uniform> t: Tile;
@group(0) @binding(2) var<storage, read_write> count: atomic<u32>;
@group(0) @binding(3) var<storage, read_write> hits: array<vec2<u32>>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= t.cols || id.y >= t.rows) { return; }
    let i = t.row0 + id.y;
    let j = t.col0 + id.x;
    if (j <= i) { return; }
    var sum = vec4<f32>(0.0);
    for (var k = 0u; k < t.words; k++) {
        sum += v[i * t.words + k] * v[j * t.words + k];
    }
    if (sum.x + sum.y + sum.z + sum.w >= t.floor) {
        hits[atomicAdd(&count, 1u)] = vec2<u32>(i, j);
    }
}
"#;

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    failed: Arc<AtomicBool>,
}

/// The dedicated card, opened once. `None` on a machine without one.
fn gpu() -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    GPU.get_or_init(Gpu::open).as_ref()
}

/// Whether a set of `len` vectors is worth handing to a card this machine has.
pub fn takes(len: usize) -> bool {
    len >= MIN_VECTORS && gpu().is_some()
}

/// Calls `hit(i, j)` for every pair `i < j` of `vectors` that may reach
/// `threshold`. `false` means the screen did not finish and whatever `hit`
/// received is incomplete.
pub fn screen(vectors: &[&[f32]], threshold: f64, hit: impl FnMut(usize, usize)) -> bool {
    let Some(gpu) = gpu() else {
        return false;
    };
    let dims = vectors.first().map_or(0, |v| v.len());
    // The shader reads vectors of one width, four components at a time.
    if dims == 0 || !dims.is_multiple_of(4) || vectors.iter().any(|v| v.len() != dims) {
        return false;
    }
    let limits = gpu.device.limits();
    let bytes = vectors.len() as u64 * dims as u64 * 4;
    if bytes > limits.max_storage_buffer_binding_size || bytes > limits.max_buffer_size {
        return false;
    }
    let mut unit = Vec::with_capacity(vectors.len() * dims);
    for v in vectors {
        push_unit(&mut unit, v);
    }
    let done = gpu.run(&unit, dims, threshold as f32 - SCREEN_SLACK, hit);
    if done.is_none() || gpu.failed.load(Ordering::SeqCst) {
        tracing::warn!("the GPU twin screen failed, comparing on the CPU instead");
        return false;
    }
    true
}

impl Gpu {
    fn open() -> Option<Gpu> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .ok()?;
        // An integrated card is slower than the processor at this kind of work.
        if adapter.get_info().device_type != wgpu::DeviceType::DiscreteGpu {
            return None;
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .ok()?;
        // Without a handler wgpu panics on an error such as running out of
        // video memory. Record it and let the processor do the work.
        let failed = Arc::new(AtomicBool::new(false));
        let flag = failed.clone();
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            tracing::warn!("GPU error: {error}");
            flag.store(true, Ordering::SeqCst);
        }));
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: None,
            layout: None,
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        if failed.load(Ordering::SeqCst) {
            return None;
        }
        Some(Gpu {
            device,
            queue,
            pipeline,
            failed,
        })
    }

    fn read(&self, buffer: &wgpu::Buffer, bytes: u64) -> Option<Vec<u8>> {
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(buffer, 0, &staging, 0, bytes);
        self.queue.submit([encoder.finish()]);
        staging.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .ok()?;
        let view = staging.slice(..).get_mapped_range().ok()?;
        Some(view.to_vec())
    }

    fn run(
        &self,
        unit: &[f32],
        dims: usize,
        floor: f32,
        mut hit: impl FnMut(usize, usize),
    ) -> Option<()> {
        self.failed.store(false, Ordering::SeqCst);
        let n = (unit.len() / dims) as u32;
        let storage = |size: u64| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let vectors = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(unit),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let uniform = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let count = storage(4);
        let hits = storage(u64::from(ROWS) * u64::from(COLS) * 8);
        let entries: Vec<wgpu::BindGroupEntry> = [&vectors, &uniform, &count, &hits]
            .iter()
            .enumerate()
            .map(|(i, buffer)| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: buffer.as_entire_binding(),
            })
            .collect();
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        for row0 in (0..n).step_by(ROWS as usize) {
            // Columns left of the tile's first row hold no pair with j > i.
            for col0 in (row0..n).step_by(COLS as usize) {
                let cols = COLS.min(n - col0);
                let rows = ROWS.min(n - row0);
                let tile: [u32; 8] = [
                    row0,
                    rows,
                    col0,
                    cols,
                    (dims / 4) as u32,
                    floor.to_bits(),
                    0,
                    0,
                ];
                self.queue
                    .write_buffer(&uniform, 0, bytemuck::cast_slice(&tile));
                self.queue.write_buffer(&count, 0, &0u32.to_le_bytes());
                let mut encoder = self.device.create_command_encoder(&Default::default());
                {
                    let mut pass = encoder.begin_compute_pass(&Default::default());
                    pass.set_pipeline(&self.pipeline);
                    pass.set_bind_group(0, &group, &[]);
                    pass.dispatch_workgroups(cols.div_ceil(64), rows, 1);
                }
                self.queue.submit([encoder.finish()]);
                let found = u32::from_le_bytes(self.read(&count, 4)?.try_into().ok()?);
                if self.failed.load(Ordering::SeqCst) {
                    return None;
                }
                if found > 0 {
                    for pair in self.read(&hits, u64::from(found) * 8)?.as_chunks::<8>().0 {
                        hit(
                            u32::from_le_bytes(pair[..4].try_into().ok()?) as usize,
                            u32::from_le_bytes(pair[4..].try_into().ok()?) as usize,
                        );
                    }
                }
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sweep::SweepOptions;
    use crate::sweep::twins::{cosine, find_twins};

    /// Pseudo-random vectors with near copies planted among them.
    fn vectors(len: usize) -> Vec<Vec<f32>> {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 24) as f32 - 0.5
        };
        let mut out: Vec<Vec<f32>> = (0..len)
            .map(|_| (0..64).map(|_| next()).collect())
            .collect();
        for i in (7..len).step_by(97) {
            out[i] = out[i - 7].iter().map(|x| x + next() * 0.05).collect();
        }
        out
    }

    /// Every pair at or above the threshold, walked on the CPU.
    fn expected(vectors: &[Vec<f32>], threshold: f64) -> Vec<(usize, usize, f64)> {
        let mut out = Vec::new();
        for i in 0..vectors.len() {
            for j in i + 1..vectors.len() {
                let sim = cosine(&vectors[i], &vectors[j]);
                if sim >= threshold {
                    out.push((i, j, sim));
                }
            }
        }
        out.sort_by(|a, b| b.2.total_cmp(&a.2).then((a.0, a.1).cmp(&(b.0, b.1))));
        out
    }

    #[test]
    fn the_card_finds_the_pairs_the_processor_finds() {
        // More than one tile of rows and, past `COLS`, of columns.
        let owned = vectors(COLS as usize + 1000);
        let refs: Vec<Option<&[f32]>> = owned.iter().map(|v| Some(v.as_slice())).collect();
        if !takes(refs.len()) {
            eprintln!("skipped: no dedicated graphics card");
            return;
        }
        let options = SweepOptions::default();
        let found = find_twins(&refs, &options);
        // Over the CPU cap, so only the card can have compared these.
        assert!(!found.capped && refs.len() > options.max_twin_vectors);
        let want = expected(&owned, options.twin_threshold);
        assert!(!want.is_empty());
        let got: Vec<(usize, usize, f64)> =
            found.pairs.iter().map(|p| (p.a, p.b, p.cosine)).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn mixed_widths_stay_on_the_processor() {
        let owned = [vec![1.0f32; 8], vec![1.0f32; 4]];
        let refs: Vec<&[f32]> = owned.iter().map(Vec::as_slice).collect();
        assert!(!screen(&refs, 0.9, |_, _| {}));
    }
}
