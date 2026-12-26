use super::{
    CAVE_STATS, EXTRA, HUMID_STATS, LAND_STATS, Meter, NOISE, NOISE_WORKERS, NoiseWorker,
    ORE_STATS, SURFACE_STATS, TEMP_STATS, layout::*,
};
use pumpkin_util::noise::{
    perlin::{Noise, PerlinNoise, spe::GRADIENTS},
    volume::DensityVolume,
};
use pumpkin_world::generation::noise::{
    perlin::DoublePerlinNoiseSampler,
    router::density_volume::DensityBuffer,
    spe::{BlendedField, CaveGrid, ClimateBatch, ClimateField, SIDE, SurfaceNoise},
};
use std::sync::{Mutex, MutexGuard};

fn reserve(slot: &Mutex<NoiseWorker>) -> Option<MutexGuard<'_, NoiseWorker>> {
    let mut worker = slot.try_lock().ok()?;
    worker.available().then_some(worker)
}

fn grid_meter(job: &CaveGrid<'_>) -> &'static Meter {
    if job.ore { &ORE_STATS } else { &CAVE_STATS }
}

// Byte offsets for SHUFB from [x, y, z, z-1] and its negation. Each Perlin
// gradient selects exactly two signed components, one per mask byte.
const fn selectors(far: bool) -> [u32; 16] {
    let mut masks = [0; 16];
    let mut i = 0;
    while i < GRADIENTS.len() {
        let mut axis = 0;
        let mut terms = 0;
        while axis < 3 {
            let g = GRADIENTS[i][axis];
            if g != 0.0 {
                let offset = if far && axis == 2 {
                    12
                } else {
                    axis as u32 * 4
                };
                masks[i] = (masks[i] << 8) | offset | if g < 0.0 { 16 } else { 0 };
                terms += 1;
            }
            axis += 1;
        }
        assert!(terms == 2);
        i += 1;
    }
    masks
}

const NEAR: [u32; 16] = selectors(false);
const FAR: [u32; 16] = selectors(true);

fn axis(out: &mut [u32], key: u32, relative: f32, alpha: f32) {
    out[..4].copy_from_slice(&[
        key,
        relative.to_bits(),
        (relative - 1.0).to_bits(),
        alpha.to_bits(),
    ]);
}

fn normal_x(out: &mut [u32], noise: &PerlinNoise, position: f64) {
    let (k, rel, alpha) = PerlinNoise::axis(position, noise.offset_x);
    let p = noise.permutations();
    let pair = u32::from_be_bytes([0, 0, p[(k & 255) as usize], p[((k + 1) & 255) as usize]]);
    axis(out, pair, rel, alpha);
}

fn build_table(table: &mut [u32; PAGE], p: &[u8; PERM]) {
    for i in 0..PERM {
        let a = u32::from(p[i]);
        let b = u32::from(p[(i + 1) & 255]);
        table[i] = (a << 8) | b;
        table[GRAD + i] = (NEAR[(a & 15) as usize] << 16) | FAR[(b & 15) as usize];
    }
}

// Exercise the raw limit kernel at startup, before RPCS3 has a generation
// deadline. Gradient zero is (1, 1, 0), so at (x, 0, 0) we get x - fade(x).
pub(super) fn test_limit(worker: &mut NoiseWorker) -> Result<(), &'static str> {
    let input = &mut *worker.input;
    let x = 0.25;
    let fade = pumpkin_util::math::smoothstep(x);
    let page = &mut input.coordinates[0];
    page[LAYER_COUNT] = 1;
    page[AMP..AMP + 4].fill(1.0_f32.to_bits());
    for i in 0..GRID {
        axis(&mut page[X + 4 * i..], 0, x, fade);
        axis(&mut page[Z + 4 * i..], 0, 0.0, 0.0);
    }
    axis(&mut page[Y..], 0, 0.0, 0.0);
    build_table(&mut input.tables[0], &[0; PERM]);
    input.resident = false;
    let mailbox = worker.mailbox.as_mut().ok_or("missing mailbox")?;
    if !mailbox.submit(REFRESH | 1) {
        return Err("startup mailbox unavailable");
    }
    mailbox.collect(crate::mailbox::STARTUP_TIMEOUT)?;
    // SAFETY: the matching reply follows the PUT, and startup owns the worker.
    let output = unsafe { &*worker.output.get() };
    if output[..GRID * GRID]
        .iter()
        .any(|&bits| bits != (x - fade).to_bits())
    {
        return Err("limit noise check failed");
    }
    Ok(())
}

// Adjacent chunks share Y coordinates. Match every input to the axis calculation,
// including both smear parameters, even after a change of sampler or dimension.
struct VerticalAxis {
    key: (i32, i32, usize, [u64; 3]),
    words: [u32; MAX_Y * 4],
}

impl VerticalAxis {
    fn write(
        &mut self,
        page: &mut [u32],
        volume: &DensityVolume,
        scale: f64,
        [offset, smear]: [u64; 2],
        sample: impl Fn(f64) -> (i32, f32, f32),
    ) {
        let key = (
            volume.min_block_y,
            volume.step_block_y,
            volume.size_y,
            [scale.to_bits(), offset, smear],
        );
        let values = &mut self.words[..volume.size_y * 4];
        if self.key != key {
            for (y, coord) in values.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (floor, relative, alpha) = sample(f64::from(volume.block_y(y)) * scale);
                axis(coord, floor as u32, relative, alpha);
            }
            self.key = key;
        }
        page[Y..Y + values.len()].copy_from_slice(values);
    }
}

#[repr(C)]
pub(super) struct Input {
    coordinates: [[u32; PAGE]; OCTAVES],
    tables: [[u32; PAGE]; OCTAVES],
    upload: [[u32; PAGE]; FLAT_LAYERS],
    // Match the exact permutations, even if a new sampler reuses an old address.
    keys: [[u8; PERM]; OCTAVES],
    resident: bool,
    flat_keys: [[u8; PERM]; CACHE_PAGES],
    vertical: Vec<VerticalAxis>,
}

impl Input {
    pub const EMPTY: Self = Self {
        coordinates: [[0; PAGE]; OCTAVES],
        tables: [[0; PAGE]; OCTAVES],
        upload: [[0; PAGE]; FLAT_LAYERS],
        keys: [[0; PERM]; OCTAVES],
        resident: false,
        flat_keys: [[0; PERM]; CACHE_PAGES],
        vertical: Vec::new(),
    };

    fn reserve_axes(&mut self) {
        if self.vertical.is_empty() {
            self.vertical
                .resize_with(OCTAVES + CACHE_PAGES - SHORT_STACK, || VerticalAxis {
                    key: (0, 0, 0, [0; 3]),
                    words: [0; MAX_Y * 4],
                });
        }
    }

    fn normal(
        &mut self,
        noise: &DoublePerlinNoiseSampler,
        first: usize,
        rows: usize,
        columns: usize,
        height: usize,
    ) -> Option<u8> {
        let layers = noise.normal().layers();
        if layers.is_empty() || layers.len() > FLAT_LAYERS {
            return None;
        }
        let keys = self.flat_keys.get_mut(first..first + layers.len())?;
        let refresh = layers
            .iter()
            .zip(&*keys)
            .any(|(layer, key)| layer.noise.permutations() != key);
        if refresh {
            for ((layer, key), table) in layers.iter().zip(keys).zip(&mut self.upload) {
                *key = *layer.noise.permutations();
                build_table(table, key);
            }
        }
        self.coordinates[0][..4].copy_from_slice(&[
            layers.len() as u32,
            (FLAT_CACHE + first * PAGE * 4) as u32,
            rows as u32 | ((height as u32 - 1) << ROW_BITS),
            columns as u32,
        ]);
        let words = 4 + layers.len() * (Y + height * 4);
        let command = (MAX_Y + (words * 4).div_ceil(COORD_BYTES)) as u8;
        Some(command | if refresh { REFRESH } else { 0 })
    }
}

const _: () = assert!(std::mem::offset_of!(Input, upload) == NOISE_IN * 4);

fn prepare(job: &BlendedField<'_>, volume: &DensityVolume, input: &mut Input) -> u8 {
    input.reserve_axes();
    input.coordinates[0][LAYER_COUNT] = job.stack.layers.len() as u32;
    let mut refresh = !input.resident;
    for (index, layer) in job.stack.layers.iter().enumerate() {
        let page = &mut input.coordinates[index];
        let table = &mut input.tables[index];
        let xz_scale = job.xz_scale * layer.frequency;
        let p = layer.noise.permutations();
        let y_scale = job.y_scale * layer.frequency;
        if !input.resident || input.keys[index] != *p {
            refresh = true;
            input.keys[index] = *p;
            build_table(table, p);
        }
        page[AMP..AMP + 4].fill(layer.amplitude.to_bits());
        for x in 0..GRID {
            let (floor, relative, alpha) = layer
                .noise
                .column_x(f64::from(volume.block_x(x)) * xz_scale);
            let perm = table[(floor & 255) as usize];
            axis(&mut page[X + 4 * x..], perm, relative, alpha);
        }
        input.vertical[index].write(
            page,
            volume,
            y_scale,
            layer.noise.vertical_parameters(),
            |position| layer.noise.column_y(position),
        );
        for z in 0..GRID {
            let (floor, relative, alpha) = layer
                .noise
                .column_z(f64::from(volume.block_z(z)) * xz_scale);
            axis(&mut page[Z + 4 * z..], floor as u32, relative, alpha);
        }
    }
    // Only available() can admit the next command, after the matching reply.
    input.resident = true;
    volume.size_y as u8 | if refresh { REFRESH } else { 0 }
}

struct Plane {
    x: [f64; SIDE],
    z: [f64; SIDE],
    field: Option<ClimateField>,
}

impl Plane {
    fn rows(&self) -> usize {
        if self.field.is_some() {
            SIDE / 2
        } else {
            SIDE * 3 / 4
        }
    }

    fn prepare(&self, noise: &DoublePerlinNoiseSampler, input: &mut Input) -> Option<u8> {
        let layers = noise.normal().layers();
        let (first, capacity) = match self.field {
            None => (0, SHORT_STACK),
            Some(ClimateField::Temperature) => (SHORT_STACK, SHORT_STACK),
            Some(ClimateField::Humidity) => (2 * SHORT_STACK, SHORT_STACK),
            Some(ClimateField::Continentalness) => (3 * SHORT_STACK, FLAT_LAYERS),
        };
        if layers.len() > capacity {
            return None;
        }
        let columns = if self.field.is_some() { 1 } else { SIDE };
        let rows = self.rows();
        let command = input.normal(noise, first, rows, columns, 1)?;
        let axes = &mut input.coordinates.as_flattened_mut()[4..];
        for (layer, page) in layers.iter().zip(axes.as_chunks_mut::<FLAT_PAGE>().0) {
            let n = &layer.noise;
            page[AMP..AMP + 4].fill(layer.amplitude.to_bits());
            let (y, rel, alpha) = PerlinNoise::axis(0.0, n.offset_y);
            axis(&mut page[Y..], y as u32, rel, alpha);
            for (x, &coordinate) in self.x[..if self.field.is_some() { rows } else { SIDE }]
                .iter()
                .enumerate()
            {
                normal_x(&mut page[X + x * 4..], n, coordinate * layer.frequency);
            }
            for (z, &coordinate) in self.z[..rows].iter().enumerate() {
                let (k, rel, alpha) = PerlinNoise::axis(coordinate * layer.frequency, n.offset_z);
                axis(&mut page[Z + z * 4..], k as u32, rel, alpha);
            }
        }
        Some(command)
    }
}

pub(super) fn surface(noise: &DoublePerlinNoiseSampler, x: i32, z: i32) -> Option<SurfaceNoise> {
    let plane = Plane {
        x: std::array::from_fn(|i| f64::from(x + i as i32)),
        z: std::array::from_fn(|i| f64::from(z + i as i32)),
        field: None,
    };
    let mut output = [0.0; SIDE * SIDE];
    sample_plane(noise, plane, &mut output).then_some(output)
}

pub(super) fn climate(job: ClimateBatch<'_>, output: &mut [f32]) -> bool {
    let plane = Plane {
        x: job.x,
        z: job.z,
        field: Some(job.field),
    };
    sample_plane(job.sampler, plane, output)
}

fn sample_plane(noise: &DoublePerlinNoiseSampler, plane: Plane, output: &mut [f32]) -> bool {
    let meter = match plane.field {
        Some(ClimateField::Temperature) => &TEMP_STATS,
        Some(ClimateField::Humidity) => &HUMID_STATS,
        Some(ClimateField::Continentalness) => &LAND_STATS,
        None => &SURFACE_STATS,
    };
    let Some(mut worker) = reserve(&EXTRA).or_else(|| NOISE.iter().find_map(reserve)) else {
        return false;
    };
    let Some(command) = plane.prepare(noise, &mut worker.input) else {
        return false;
    };
    let row_len = output.len() / SIDE;
    let band = plane.rows() * row_len;
    if !worker.submit_noise(command, meter, 0, band) {
        return false;
    }
    let fill = |values: &mut [f32], start: usize| {
        for (i, value) in values.iter_mut().enumerate() {
            let point = start + i;
            let (xi, zi) = if plane.field.is_some() {
                (point, point)
            } else {
                (point % SIDE, point / SIDE)
            };
            *value = noise.sample(plane.x[xi], 0.0, plane.z[zi]);
        }
    };
    let (first, second) = output.split_at_mut(band);
    fill(second, band);
    finish_grid(&mut worker, first, row_len, |dst, row, _| {
        fill(dst, row * row_len);
    });
    true
}

pub(super) fn sample(
    volume: &DensityVolume,
    fields: [BlendedField<'_>; 3],
    mut out: [&mut [f32]; 3],
) {
    crate::platform::checkpoint();
    let fill = |i: usize, dst: &mut [f32], start: usize, planes: usize| {
        let sub = DensityVolume {
            size_z: planes,
            min_block_z: volume.block_z(start),
            ..*volume
        };
        let job = &fields[i];
        job.stack
            .add_to_volume(dst, &sub, job.xz_scale, job.y_scale, 1.0);
    };
    let supported =
        volume.size_x == GRID && volume.size_z == GRID && (1..=MAX_Y).contains(&volume.size_y);
    let pending = std::array::from_fn::<_, { NOISE_WORKERS + 1 }, _>(|i| {
        let job = &fields[i];
        if !supported || !(1..=OCTAVES).contains(&job.stack.layers.len()) {
            return None;
        }
        // Keep limit tables on their usual workers. A spare sixth SPE
        // can start the main field while both limits are still running.
        let (mut worker, meter) = if let Some(slot) = NOISE.get(i) {
            (
                reserve(slot).or_else(|| reserve(&EXTRA))?,
                &super::NOISE_STATS,
            )
        } else {
            (reserve(&EXTRA)?, &super::MAIN_STATS)
        };
        let command = prepare(job, volume, &mut worker.input);
        worker
            .submit_noise(command, meter, 0, out[i].len())
            .then_some(worker)
    });
    for (i, (target, worker)) in out.iter_mut().zip(&pending).enumerate() {
        if worker.is_none() {
            fill(i, target, 0, volume.size_z);
        }
    }
    for (i, (target, worker)) in out.into_iter().zip(pending).enumerate() {
        let Some(mut worker) = worker else {
            continue;
        };
        finish_grid(
            &mut worker,
            target,
            GRID * volume.size_y,
            |dst, z, count| {
                fill(i, dst, z, count);
            },
        );
    }
}

fn finish_grid(
    worker: &mut NoiseWorker,
    target: &mut [f32],
    stride: usize,
    fill: impl Fn(&mut [f32], usize, usize),
) {
    let name = worker.meter.name;
    // Each step covers one independent plane or column. Working backwards
    // leaves the untouched prefix zeroed for add_to_volume.
    let mut remaining = target.len() / stride;
    while remaining > 1 && !worker.poll() && worker.active {
        remaining -= 1;
        let offset = remaining * stride;
        fill(&mut target[offset..offset + stride], remaining, 1);
    }
    let end = remaining * stride;
    if !worker.finish_generation(|data, check| {
        if check {
            fill(&mut target[..end], 0, remaining);
            if let Some(k) = target.iter().zip(data).position(|(a, b)| a.to_bits() != *b) {
                tracing::warn!(
                    "SPE {name} mismatch at {k}: PPU {:08x}, SPE {:08x}",
                    target[k].to_bits(),
                    data[k]
                );
                return None;
            }
            Some(target.len())
        } else {
            let target = &mut target[..end];
            for (dst, &bits) in target.iter_mut().zip(data) {
                *dst = f32::from_bits(bits);
                if !dst.is_finite() {
                    // add_to_volume accumulates, so discard the whole partial copy first.
                    target.fill(0.0);
                    fill(target, 0, remaining);
                    return None;
                }
            }
            Some(end)
        }
    }) {
        fill(&mut target[..end], 0, remaining);
    }
}

fn prepare_caves(job: &CaveGrid<'_>, input: &mut Input, start: usize, count: usize) -> Option<u8> {
    let v = job.volume;
    input.reserve_axes();
    let command = input.normal(
        job.sampler,
        SHORT_STACK + job.first_page,
        count,
        GRID,
        v.size_y,
    )?;
    let axes = &mut input.coordinates.as_flattened_mut()[4..];
    let pages = axes.chunks_exact_mut(Y + 4 * v.size_y);
    for (index, (layer, page)) in job.sampler.normal().layers().iter().zip(pages).enumerate() {
        let n = &layer.noise;
        // Match NoiseStack::add_to_volume: scale the frequency before the position.
        let xz = job.xz_scale * layer.frequency;
        let vertical = job.y_scale * layer.frequency;
        page[AMP..AMP + 4].fill(layer.amplitude.to_bits());
        for x in 0..GRID {
            normal_x(&mut page[X + 4 * x..], n, f64::from(v.block_x(x)) * xz);
        }
        for z in 0..count {
            let (k, rel, alpha) =
                PerlinNoise::axis(f64::from(v.block_z(start + z)) * xz, n.offset_z);
            axis(&mut page[Z + z * 4..], k as u32, rel, alpha);
        }
        input.vertical[OCTAVES + job.first_page + index].write(
            page,
            v,
            vertical,
            [n.offset_y.to_bits(), 0],
            |position| PerlinNoise::axis(position, n.offset_y),
        );
    }
    Some(command)
}

fn supported(job: &CaveGrid<'_>) -> bool {
    let v = job.volume;
    v.size_x == GRID
        && v.size_z == GRID
        && (2..=MAX_Y).contains(&v.size_y)
        && job.sampler.normal().layers().len() == job.pages
        && SHORT_STACK + job.first_page + job.pages <= CACHE_PAGES
}

fn fill_cave(job: &CaveGrid<'_>, dst: &mut [f32], [x, z]: [usize; 2], planes: usize) {
    let v = job.volume;
    let region = DensityVolume {
        min_block_x: v.block_x(x),
        min_block_z: v.block_z(z),
        size_x: dst.len() / (planes * v.size_y),
        size_z: planes,
        ..*v
    };
    job.sampler
        .add_to_volume(dst, &region, job.xz_scale, job.y_scale, 1.0);
}

// Submit the next fields before sampling the last one. The in-flight
// fields are disjoint and can complete in any order.
pub(super) fn branches(jobs: &[CaveGrid<'_>], outputs: &mut [DensityBuffer]) -> bool {
    crate::platform::checkpoint();
    if jobs.len() < 2 || !jobs.iter().all(supported) {
        return false;
    }
    let mut next = 0;
    let pending = std::array::from_fn::<_, { NOISE_WORKERS + 1 }, _>(|i| {
        if next + 1 >= jobs.len() {
            return None;
        }
        let slot = if i == 0 { &EXTRA } else { &NOISE[i - 1] };
        let mut worker = reserve(slot)?;
        let job = &jobs[next];
        let arg = prepare_caves(job, &mut worker.input, 0, GRID)?;
        if !worker.submit_noise(arg, grid_meter(job), job.field, outputs[next].len()) {
            return None;
        }
        next += 1;
        Some(worker)
    });
    for (job, output) in jobs[next..].iter().zip(&mut outputs[next..]) {
        output.fill(0.0);
        if !caves(job, output) {
            fill_cave(job, output, [0, 0], GRID);
        }
    }
    for (mut worker, (job, output)) in pending.into_iter().flatten().zip(jobs.iter().zip(outputs)) {
        output.fill(0.0);
        finish_grid(
            &mut worker,
            output,
            GRID * job.volume.size_y,
            |dst, z, count| {
                fill_cave(job, dst, [0, z], count);
            },
        );
    }
    true
}

// Give each noise worker two independent planes. The PPU starts with the fifth.
const CAVE_PLANES: usize = GRID / NOISE_WORKERS;

pub(super) fn caves(job: &CaveGrid<'_>, buffer: &mut [f32]) -> bool {
    crate::platform::checkpoint();
    if !supported(job) {
        return false;
    }
    let plane = GRID * job.volume.size_y;
    let mut split = 0;
    let slots = if job.ore {
        [&EXTRA, &NOISE[0], &NOISE[1]]
    } else {
        [&NOISE[0], &NOISE[1], &EXTRA]
    };
    let pending = slots.map(|slot| {
        if split + CAVE_PLANES > GRID {
            return None;
        }
        let mut worker = reserve(slot)?;
        let arg = prepare_caves(job, &mut worker.input, split, CAVE_PLANES)?;
        if !worker.submit_noise(arg, grid_meter(job), job.field, CAVE_PLANES * plane) {
            return None;
        }
        split += CAVE_PLANES;
        Some(worker)
    });
    if split == 0 {
        return false;
    }

    // Fill all unassigned planes before taking work back from either SPE.
    let (bands, tail) = buffer.split_at_mut(split * plane);
    fill_cave(job, tail, [0, split], GRID - split);
    for (i, (band, mut worker)) in bands
        .chunks_exact_mut(plane * CAVE_PLANES)
        .zip(pending.into_iter().flatten())
        .enumerate()
    {
        // A pending reply costs one PPU column per poll. A final fallback
        // or verification can cover a prefix spanning both planes.
        finish_grid(&mut worker, band, job.volume.size_y, |dst, col, _| {
            let z = i * CAVE_PLANES + col / GRID;
            for (row, slice) in dst.chunks_mut(plane).enumerate() {
                fill_cave(job, slice, [col % GRID, z + row], 1);
            }
        });
    }
    true
}
