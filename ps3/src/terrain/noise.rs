use super::{HUMID_STATS, LAND_STATS, NOISE, NOISE_WORKERS, SURFACE_STATS, TEMP_STATS, layout::*};
use pumpkin_util::noise::{
    perlin::{Noise, PerlinNoise, spe::GRADIENTS},
    volume::DensityVolume,
};
use pumpkin_world::generation::noise::{
    perlin::DoublePerlinNoiseSampler,
    spe::{ClimateBatch, ClimateField, LimitFields, SIDE, SurfaceNoise},
};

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

fn build_table(table: &mut [u32; PAGE], p: &[u8; PERM]) {
    for i in 0..PERM {
        let a = u32::from(p[i]);
        let b = u32::from(p[(i + 1) & 255]);
        table[i] = (a << 8) | b;
        table[GRAD + i] = (NEAR[(a & 15) as usize] << 16) | FAR[(b & 15) as usize];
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
}

impl Input {
    pub const EMPTY: Self = Self {
        coordinates: [[0; PAGE]; OCTAVES],
        tables: [[0; PAGE]; OCTAVES],
        upload: [[0; PAGE]; FLAT_LAYERS],
        keys: [[0; PERM]; OCTAVES],
        resident: false,
        flat_keys: [[0; PERM]; CACHE_PAGES],
    };
}

const _: () = assert!(std::mem::offset_of!(Input, upload) == NOISE_IN * 4);

fn prepare(job: &LimitFields<'_>, input: &mut Input, side: usize) -> u8 {
    let volume = job.volume;
    let mut refresh = !input.resident;
    for (index, layer) in job.stacks[side].layers.iter().enumerate() {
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
        for y in 0..volume.size_y {
            let (floor, relative, alpha) =
                layer.noise.column_y(f64::from(volume.block_y(y)) * y_scale);
            axis(&mut page[Y + 4 * y..], floor as u32, relative, alpha);
        }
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
    fn prepare(&self, noise: &DoublePerlinNoiseSampler, input: &mut Input) -> Option<u8> {
        let layers = noise.normal().layers();
        let (first, capacity) = match self.field {
            None => (0, SHORT_STACK),
            Some(ClimateField::Temperature) => (SHORT_STACK, SHORT_STACK),
            Some(ClimateField::Humidity) => (2 * SHORT_STACK, SHORT_STACK),
            Some(ClimateField::Continentalness) => (3 * SHORT_STACK, FLAT_LAYERS),
        };
        if layers.is_empty() || layers.len() > capacity {
            return None;
        }
        let refresh = layers
            .iter()
            .zip(&input.flat_keys[first..])
            .any(|(layer, key)| layer.noise.permutations() != key);
        let (header, axes) = input.coordinates.as_flattened_mut().split_at_mut(4);
        header.copy_from_slice(&[
            layers.len() as u32,
            (FLAT_CACHE + first * PAGE * 4) as u32,
            ROWS as u32,
            if self.field.is_some() { 1 } else { SIDE as u32 },
        ]);
        for (i, (layer, page)) in layers
            .iter()
            .zip(axes.as_chunks_mut::<FLAT_PAGE>().0)
            .enumerate()
        {
            let n = &layer.noise;
            let p = n.permutations();
            if refresh {
                input.flat_keys[first + i] = *p;
                build_table(&mut input.upload[i], p);
            }
            page[AMP..AMP + 4].fill(layer.amplitude.to_bits());
            let (y, rel, alpha) = PerlinNoise::axis(0.0, n.offset_y);
            axis(&mut page[Y..], y as u32, rel, alpha);
            for (x, &coordinate) in self.x[..if self.field.is_some() { ROWS } else { SIDE }]
                .iter()
                .enumerate()
            {
                let (k, rel, alpha) = PerlinNoise::axis(coordinate * layer.frequency, n.offset_x);
                let pair =
                    u32::from_be_bytes([0, 0, p[(k & 255) as usize], p[((k + 1) & 255) as usize]]);
                axis(&mut page[X + x * 4..], pair, rel, alpha);
            }
            for (z, &coordinate) in self.z[..ROWS].iter().enumerate() {
                let (k, rel, alpha) = PerlinNoise::axis(coordinate * layer.frequency, n.offset_z);
                axis(&mut page[Z + z * 4..], k as u32, rel, alpha);
            }
        }
        Some(if refresh { REFRESH } else { 0 })
    }
}

const ROWS: usize = SIDE / 2;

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
    let Some(mut worker) = NOISE.iter().find_map(|slot| {
        let mut worker = slot.try_lock().ok()?;
        worker.available().then_some(worker)
    }) else {
        return false;
    };
    let Some(command) = plane.prepare(noise, &mut worker.input) else {
        return false;
    };
    if !worker.submit_noise(command, meter) {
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
    let band = output.len() / 2;
    let (first, second) = output.split_at_mut(band);
    fill(second, band);
    if !worker.finish(|data, check| {
        if check {
            fill(first, 0);
            if first.iter().zip(data).any(|(v, &bits)| v.to_bits() != bits) {
                return None;
            }
        } else {
            for (v, &bits) in first.iter_mut().zip(data) {
                *v = f32::from_bits(bits);
                if !v.is_finite() {
                    fill(first, 0);
                    return None;
                }
            }
        }
        Some(band)
    }) {
        fill(first, 0);
    }
    true
}

pub(super) fn sample(job: &LimitFields<'_>, mut out: [&mut [f32]; 2], main: &mut dyn FnMut()) {
    let volume = job.volume;
    let fill = |i: usize, dst: &mut [f32], start: usize, planes: usize| {
        let sub = DensityVolume {
            size_z: planes,
            min_block_z: volume.block_z(start),
            ..*volume
        };
        job.stacks[i].add_to_volume(dst, &sub, job.xz_scale, job.y_scale, 1.0);
    };
    let supported =
        volume.size_x == GRID && volume.size_z == GRID && (1..=MAX_Y).contains(&volume.size_y);
    let pending = std::array::from_fn::<_, NOISE_WORKERS, _>(|i| {
        if !supported || job.stacks[i].layers.len() != OCTAVES {
            return None;
        }
        let mut worker = NOISE[i].try_lock().ok()?;
        if !worker.available() {
            return None;
        }
        let command = prepare(job, &mut worker.input, i);
        worker
            .submit_noise(command, &super::NOISE_STATS)
            .then_some(worker)
    });
    main();
    for (i, (target, worker)) in out.iter_mut().zip(&pending).enumerate() {
        if worker.is_none() {
            fill(i, target, 0, volume.size_z);
        }
    }
    for (i, (target, worker)) in out.into_iter().zip(pending).enumerate() {
        let Some(mut worker) = worker else {
            continue;
        };
        // Work backwards while the SPE finishes. Each plane is independent,
        // and the untouched prefix is still zero for add_to_volume.
        let plane = GRID * volume.size_y;
        let mut remaining = GRID;
        while remaining > 1 && !worker.poll() && worker.active {
            remaining -= 1;
            let offset = remaining * plane;
            fill(i, &mut target[offset..offset + plane], remaining, 1);
        }
        let end = remaining * plane;
        if !worker.finish(|data, check| {
            if check {
                fill(i, &mut target[..end], 0, remaining);
                if let Some(k) = target.iter().zip(data).position(|(a, b)| a.to_bits() != *b) {
                    tracing::warn!(
                        "SPE noise mismatch at {k}: PPU {:08x}, SPE {:08x}",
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
                        fill(i, target, 0, remaining);
                        return None;
                    }
                }
                Some(end)
            }
        }) {
            fill(i, &mut target[..end], 0, remaining);
        }
    }
}
