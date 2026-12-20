use super::{NOISE, NOISE_WORKERS, layout::*};
use pumpkin_util::noise::{
    perlin::{Noise, spe::GRADIENTS},
    volume::DensityVolume,
};
use pumpkin_world::generation::noise::spe::LimitFields;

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

#[repr(C)]
pub(super) struct Input {
    coordinates: [[u32; PAGE]; OCTAVES],
    tables: [[u32; PAGE]; OCTAVES],
    // Match the exact permutations, even if a new sampler reuses an old address.
    keys: [[u8; PERM]; OCTAVES],
    resident: bool,
}

impl Input {
    pub const EMPTY: Self = Self {
        coordinates: [[0; PAGE]; OCTAVES],
        tables: [[0; PAGE]; OCTAVES],
        keys: [[0; PERM]; OCTAVES],
        resident: false,
    };
}

const _: () = assert!(std::mem::offset_of!(Input, keys) == NOISE_IN * 4);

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
            for i in 0..PERM {
                let a = u32::from(p[i]);
                let b = u32::from(p[(i + 1) & 255]);
                table[i] = (a << 8) | b;
                table[GRAD + i] = (NEAR[(a & 15) as usize] << 16) | FAR[(b & 15) as usize];
            }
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
        for z in 0..PLANES {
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
        worker.submit(command).then_some(worker)
    });
    main();
    let band = GRID * PLANES * volume.size_y;
    for (i, (target, worker)) in out.iter_mut().zip(&pending).enumerate() {
        if worker.is_some() {
            fill(i, &mut target[band..], PLANES, GRID - PLANES);
        } else {
            fill(i, target, 0, volume.size_z);
        }
    }
    for (i, (target, worker)) in out.into_iter().zip(pending).enumerate() {
        let Some(mut worker) = worker else {
            continue;
        };
        let target = &mut target[..band];
        if !worker.finish(|data, check| {
            if check {
                fill(i, target, 0, PLANES);
                if let Some(k) = target.iter().zip(data).position(|(a, b)| a.to_bits() != *b) {
                    tracing::warn!(
                        "SPE noise mismatch at {k}: PPU {:08x}, SPE {:08x}",
                        target[k].to_bits(),
                        data[k]
                    );
                    return None;
                }
            } else {
                for (dst, &bits) in target.iter_mut().zip(data) {
                    *dst = f32::from_bits(bits);
                    if !dst.is_finite() {
                        // add_to_volume accumulates, so discard the whole partial copy first.
                        target.fill(0.0);
                        fill(i, target, 0, PLANES);
                        return None;
                    }
                }
            }
            Some(band)
        }) {
            fill(i, target, 0, PLANES);
        }
    }
}
