# Pumpkin on PlayStation 3

This builds the existing Pumpkin dedicated server for the Cell PPU. The PS3
window shows the server log. Join from a separate Java Edition client to play.

[Terrain 1.14](#optional-spe-terrain-experiment) builds Pumpkin
[0.3.1+26.4.1-26.70](https://github.com/Pumpkin-MC/Pumpkin/commit/07c5eb107981e8d8128d55bffa96ed9d1b480b6d)
for **Java Edition 26.4.1** (protocol 779). Use `--terrain` for the new
title and save directory. The other build variants reuse their old save
directories. Back those up before running a new build against them.

**Use only on a trusted LAN.** New installations listen on all IPv4 interfaces
at `0.0.0.0:25565`. The server runs offline without authentication or
encryption, so clients can choose another player's name. Keep port forwarding
off. This default also applies when running in RPCS3.

## Install on a PS3 with custom firmware

Back up `/dev_hdd0/data/PUMPKIN01` while the server is stopped. Packages
01.01 (LAN), 01.02 (performance display) and 01.03 (optimized build)
share the same title ID and save directory. Install 01.02 first if you
want a baseline. You can also go straight from 01.01 to 01.03.

1. Copy `Pumpkin-LAN.pkg` to the root of a FAT32 USB stick.
2. Select **Game → Package Manager → Install Package Files → Standard**
   on the PS3 and choose the package.
3. Launch **Pumpkin - LAN Server** and wait for `Server is now running`.
4. In **Minecraft Java Edition 26.4.1** on a PC on the same network, choose
   **Multiplayer → Direct Connection**. Enter the PS3's current IP followed
   by `:25565`, for example `192.168.1.42:25565`. Find it under
   [Settings → System Settings → System Information](https://manuals.playstation.net/document/en/ps3/3_10/settings/systeminfo.html).
   The address `0.0.0.0` on the console means Pumpkin accepts connections
   on every IPv4 interface.
5. Select **PS → Quit Game** and let the server finish saving.

## Run in RPCS3

1. Set up [RPCS3](https://rpcs3.net/quickstart) with
   [Sony's PS3 firmware](https://www.playstation.com/en-us/support/hardware/ps3/system-software/).
2. Choose **File → Boot SELF/ELF** and open `EBOOT.ELF` from the extracted
   archive or from `ps3/dist/` after a local build.
   The first LLVM compilation can take several minutes. Use Vulkan and the
   default PPU LLVM recompiler for play. The static interpreter starts faster
   but generating new terrain can take much longer.
3. Wait for `Server is now running`. Connect from **Java Edition 26.4.1** on
   the same PC at `127.0.0.1:25565`. Pumpkin logs joins and leaves on screen
   and mirrors the output to RPCS3's `TTY.log`.
4. Close the game window and confirm **Exit Game?** to let Pumpkin save
   and shut down. A level-four operator can also use `/stop`. Wait for the
   emulator to finish. Look for `Completed save!` and `The server has stopped.`
   in `TTY.log`. One last performance sample can follow these lines.
   A forced stop can interrupt a world save.

The PS3 window is output only. The display uses two RSX framebuffers and
keeps a screenful of recent lines. The bundled bitmap font covers basic
Latin. Unsupported characters appear as `?`.

### Read the performance display

The status rows above the log refresh about every five seconds. The same samples
go to the local TTY. They stay on the console or in RPCS3's `TTY.log`.

- **TICK** shows completed ticks, elapsed seconds, ticks per second (TPS)
  and average and longest tick work in milliseconds. The normal target is
  20 TPS, or 50 ms per tick. Sleep counts towards elapsed time only.
  Catch-up can briefly exceed 20 TPS. A stall can leave a window with no
  completed ticks. The wide display also shows p99 and the count of ticks
  over 50 ms. A p99 of 40 ms means at least 99% of ticks took 40 ms or less.
- In the TTY, **PPU >50 ms** counts ticks over 50 and 100 ms. It also
  reports p95 and p99 in microseconds for the current window, using
  nearest ranks. A window with no ticks or more than 256 ticks omits
  the percentiles. **PHASE peak us** breaks down world work during
  the longest tick in that window. It excludes work outside the measured
  phases. Use individual tick times for a whole-run percentile.
- **MEM** shows live and reserved Rust heap memory, then free PS3 user
  memory, in MiB. A failed firmware query shows `n/a`. These snapshots
  can miss brief peaks.
- **GEN** counts generation stage jobs, including failed attempts, and sums
  their elapsed times. Several workers can overlap. **ENC** counts inputs to
  Java chunk encoding batches, including cache hits, and sums the time
  spent preparing those batches. Both report milliseconds in the window
  where the job finishes. Network delivery time is separate.
- The next two **GEN** rows break that total down by stage. Each pair is
  the number of jobs followed by total milliseconds. Structures include
  starts and references. Other includes spawning and finalization.
- **DENS** measures final density sampling, ore vein sampling, interpolation
  and block placement. These timings overlap the stage totals. Interpolation
  is part of sampling. Inner work can finish in an earlier window than the
  stage that contains it.

To compare builds, use the same seed, client and settings. Record the
display during login, while standing still and while exploring new terrain.
Save, quit and repeat on the saved world to isolate generation costs.

### Data and connections

The first boot creates `pumpkin.toml`, `data/` and `world/` under
`/dev_hdd0/data/PUMPKIN01`. In RPCS3 this is inside the emulator's virtual
HDD. Edit the configuration with the server stopped. Back up the directory
before using an existing world.

Existing offline configurations keep their `[networking.java]` address.
For local-only play, use `address = "127.0.0.1:25565"`. For LAN play with
an earlier configuration, use `address = "0.0.0.0:25565"`. Missing or
invalid addresses in an existing file and imported online or proxy
settings fall back to loopback.

The defaults are one player, two chunks of view and simulation distance,
compression off and the normal Overworld generator.

The port leaves Bedrock, management, LAN discovery, remote telemetry, updates,
plugins, Nether and End disabled. Tokio uses one worker and at most two
blocking threads. Rayon uses one global worker plus dedicated workers for
simulation (one), compute (one), chunk I/O (one) and generation (two).
The background stronghold search runs on its own thread.

Pumpkin loads console translations at startup so the first join message
doesn't parse every locale on the network thread. When recipe sending is
enabled, it also serializes the vanilla recipe book once at startup.
This keeps about 80 KiB of packet data in memory. If custom recipes are
active, Pumpkin builds the packet from the current list instead.
Startup also builds the 256 KiB sine table so the first mob to move after
reloading a world can use it immediately.

On login the PS3 checks hidden recipe leaves against existing advancement
progress. It waits until a criterion needs tracking before allocating
an empty progress record. Completed recipes still update the tree.

When both PPU hardware threads are busy, yielding can pass the CPU
straight to another busy worker. The PS3 thread layer sleeps for at
least 0.5 ms on a yield. Threads check a shared idle window every time
they read thread-local storage. A lookup checks the last thread seen in
that 64 KiB stack region first and verifies its live stack bounds.

The tick thread can sleep for up to 1.23 ms every 13.14 ms. Other
threads can sleep for up to 1.44 ms, giving the ticker a head start
when both generation workers are busy. Terrain workers also check the
window between noise octaves and interpolation columns, during block
placement and while applying surface rules. These checks stay active
with PPU fallback. Tick rate and chunk limits stay the same.

The PS3 release uses `opt-level = 2` for `pumpkin-world`, `pumpkin-util`,
`pumpkin-core`, `pumpkin-protocol` and `pumpkin-ps3`. The other crates keep
`z` to limit executable size. Compiling `pumpkin-core` as a single codegen
unit takes longer but leaves more memory free on the PS3. The desktop
profile is unchanged.

### Optional SPE terrain experiment

**Pumpkin - Terrain 1.14** (`PMGN32612`) uses `/dev_hdd0/data/PUMPKN114`.
It can coexist with Terrain 1.13 (`PMGN32611`, `PUMPKN113`). Use the
trusted LAN setup above. The two titles have separate settings and worlds.

```sh
python ps3/build.py --terrain
python3 ps3/package.py --terrain
```

Open `ps3/dist/terrain-114/EBOOT.ELF` in RPCS3 or install
`ps3/dist/terrain-114/Pumpkin-Terrain-114.pkg` on custom firmware.

**To keep a 1.13 world**, stop both servers and back up `PUMPKN113`.
Before the first 1.14 launch, create `PUMPKN114` and copy the entire
`PUMPKN113/world` directory into it. Keep any existing 1.14 world separate.
Both versions use the same world format and Java Edition 26.4.1.

For a 1.12 world, back up `PUMPKN112` and copy its `world` directory instead.
Wait for the PUMP 1.1 conversion and the server-ready message. Terrain 1.12
cannot read upgraded chunks. To roll back, launch 1.12 with the untouched
original world and a Java 26.4 client.

1. Launch without a mode file. Join and walk into new terrain. Look for
   **2 workers** for interpolation, **noise 2** and **blocks 1**. Checked
   counts should rise while used and failed counts stay at zero. Look for
   `SPE managed cave worker ready` when the sixth SPE is available. A saved
   area may have no new terrain work.
2. After a clean verification, quit and let Pumpkin save. Use multiMAN to
   put the plain text `six` in `/dev_hdd0/data/PUMPKN114/density-mode.txt`.
   Relaunch and explore new chunks. The **noise**, **caves**, **blocks**
   and **surf** rows should show results in use.
3. If a worker fails, photograph the counters, quit and change the file to
   `0`. Removing it restores verification.

| File contents | Purpose |
| --- | --- |
| No file or `verify` | Check every timely reply against the PPU and keep the PPU output |
| `surface` or `all` | Use the five workers for interpolation, limit and cave noise, block decisions and surface work |
| `six` | Add a managed SPE for blended noise, caves, veins and surface samples |
| `aquifer` | Add nearest-point searches to the block worker in `surface` |
| `five` | Run the same workload with cave noise on the PPU for comparison |
| `profile` | Run `surface` with sampled PPU aquifer and block write timings |
| `0` | Run entirely on the PPU |

In these modes biome climate, lighting and chunk packing stay on the PPU.
For isolated tests, `1` and `2` enable interpolation alone. `noise` and
`blocks` add one group to two interpolation workers, and `both` adds the
two groups. The older `climate`, `light` and `pack` experiments each require
their own explicit file value and add only that experiment to `both`.

Compare `six` with `surface` using fresh copies of the same starting
world. Check **sixth** for one active worker and growing counts while
exploring. If the group cannot start, the five raw SPEs can still run.
Measure on the console as well as in RPCS3. Emulator timings depend on
the host and the PPU compilation cache.

The PS3 runs the tick loop on its single simulation worker. This avoids
a handoff every tick. With only one worker it also skips partitioning
entities into parallel groups and uses the existing serial tick path.
Both chunk generation workers keep their original priority and concurrency.

During a walking path search the PPU can reuse raw block classifications
and up to 256 floor heights. Each height belongs to one position and water
movement mode. Missing chunks do not supply cached floors. A section-local
index speeds up the path type lookup, and each hit still requires the full
position. The search releases both caches when it finishes. Neighbor checks,
movement costs and the search limit are unchanged.

With one strongest ticket, equally urgent `Full` tasks favor the nearest
chunk. When there are no urgent requests, the queue also starts neighboring
reads and biome jobs ahead of equal-priority structure and noise jobs.
This lets surface work advance before the entire ring of noise finishes.
For structure starts, references and noise at the same stage and priority,
the queue starts with the northwest corner that the first western
decoration job needs, then works along one edge at a time. Multiple
strongest tickets keep the original tie order. Ticket levels, simulation
and send limits stay the same.

Feature jobs that can write to overlapping chunks now follow the queue's
priority even when the earlier job is still waiting for carvers. Disjoint
jobs can still run together. A blocked dependency or a refused disk read
does not hold up unrelated decoration. Compare fresh worlds with the
same tickets and route. Moving players change which jobs are requested,
and random ticks can change blocks after generation.

When surface generation has a complete biome neighborhood, Pumpkin saves
the one-quart border needed to resolve mixed biomes at chunk edges. Live
neighbors take precedence. The fallback uses the saved border only if
its coordinates, length and biome IDs are valid. Older chunks without a
border keep the previous edge behavior when neighbors are absent.

Load and generation workers prepare the biome portion of outgoing packets
for watched chunks. Each chunk can retain one biome grid and its packed
palettes. Players share the packed data while the seed and the entire
grid, including the border, still match. The sender rechecks both on
each send. Other packet fields still come from the live chunk.

At startup a blocking worker checks up to four point-of-interest regions
around spawn. It caches missing regions and loads files up to 64 KiB each
so that the first tick can use the result without waiting for disk I/O.
Larger regions and failed reads still follow the normal on-demand path.

The PPU shares a 32 KiB height cache within each generator, reuses surface
noise samples within a column and prepares the outer material rules once
per chunk. It resolves vertical gradient bounds from the generator settings.
For a biome condition, a bit mask records which nearby biome samples match.
If all eight possible corners give the same answer, the rule uses it
directly. Mixed cells still use the seeded distance calculation. Before
testing iron and copper at every block, the PPU checks the signed range
of the vein noise. It drops a rule only if the entire field falls short of
its threshold, even before the nonpositive correction near the edges.
For layers below the known surface estimate, the PPU reuses a block only
if the preceding rules must miss for every column. Random gradients,
possible veins and mixed biomes still run through the normal rule checks.
Static jigsaw templates shuffle connector references before transforming
the matching connectors.

Two SPEs interpolate density slabs. When the next operation is the final
density squeeze, they clamp and transform the values before returning
each slab. The PPU applies the same operation to its own slabs. Both
paths retain the original rounding after each step.

On the PPU, the VMX unit compares four density samples at a time for
minimum, maximum, absolute value and range selection. It keeps the same comparison order
and inclusive lower and exclusive upper range bounds. Buffers with an
unaligned start or a partial vector use the original scalar loop.

Two more SPEs sample all five Z planes of the low and high 16-octave
limit fields. In `six` and `verify`, the managed worker can sample the
eight-octave main field concurrently or cover a busy limit worker.
The noise workers also share 19 cave fields, three vein fields and the
surface grid. They issue the four independent corner lookups together
and interleave the two X interpolations. Each operation still rounds
to the same single-precision value before the next arithmetic step.
Each worker keeps its own permutation tables. Scaled samples
of the same field reuse the tables and get fresh coordinates.
A limit table hit skips a 32 KiB transfer. Cave and surface
jobs fetch coordinates in 512-byte increments. The PPU caches the vertical
coordinates for matching grid sizes, offsets, scales and smear parameters
separately for each worker. A two-layer cave grid
with 49 samples per column takes 3 KiB per worker.

The cave selectors identify which fields the current grid needs. The
server dispatches independent fields before computing the remaining
planes. In `six` and `verify`, a one-thread LV2 group supplements the
five raw SPEs. It signals completion by DMA after sending its results.
The managed worker gets first choice of vein and surface jobs.

The fifth raw SPE selects guaranteed solid or air states and scans alternate
surface strips for stone depths and fluid heights. In `verify` and
`aquifer`, it also ranks the 12 nearby aquifer points by squared distance,
using Pumpkin's original order for ties. It returns the first four indices.
The PPU checks each index for range and uniqueness before committing a band.
It checks the order against a scalar sort for the first eligible band and
for all bands in `verify`. The PPU still coordinates the density graph,
blends the fields and handles ore selection, pressure, fluid choice, surface rules
and every world write. Unsupported grids and busy workers use the PPU path.

The first plane still primes the aquifer on the PPU. Once the aquifer
provides an air cutoff, the placement loop finds the highest positive
density above it in each column. It skips only the air above that point,
so floating terrain and lower caves keep their usual placement order.
Verified bands still compare every decision. With the aquifer as the
only sampler, positive density selects the default block directly.

When a cave or vein grid is split between workers, up to two SPEs get two
consecutive Z planes. The PPU computes all unassigned planes first. If an
SPE is still working, the PPU takes one vertical column at a time from the
end of that band and checks again after each column. Whole-field jobs and
blended noise use plane-sized steps. On a surface grid the SPE starts
with 12 rows, the PPU computes the last four, then checks for a reply
after each additional row. Only the untouched prefix can use the reply.

For the last noise column or plane, block decisions and surface depths,
the generation worker can yield up to eight times while waiting for an
SPE reply. It stops requesting yields after 6 ms. Each yield sleeps for
at least 0.5 ms, so the scheduler can wake it later. The TTY's **terrain
retries** line shows cumulative yields and elapsed microseconds. Lighting
and packet packing still fall back immediately.

A fully late result is discarded. Its buffers stay reserved until the
matching reply. If a later job finds the reply still missing after
100 ms, Pumpkin clears the worker's checks. Its next usable results must
match the PPU again. A reply still missing after two seconds, a wrong
token, a mismatch or an invalid result disables the worker. Generation
never waits for either deadline. Active modes compare the first usable
result for each task and each new set of permutations on each worker.

At startup each raw noise worker runs a known limit field and each
interpolation worker checks the squeeze calculation. This lets RPCS3
compile those paths before generation starts. The startup checks do
not count as terrain jobs or replace verification on real terrain.

The SPE rows are cumulative. **noise** and **caves** count samples,
**blocks** counts definite choices, and **surf** and **depth** show
used/checked samples and columns. **aquifer** counts point orders used
and checked. The **limit** and **caves** percentages measure how much
of the limit and cave work sent to the SPEs actually supplied terrain
values. They exclude work kept on the PPU from the start and read 0%
during verification. Partial fallback reduces this percentage even when
**late** stays at zero. The wide display and TTY show cache hits/uploads
and separate **main** and **veins** rows for the blended main field and
ore-vein noise. The TTY's **managed** row totals the sixth worker's
contribution across these jobs and overlaps the task counters.
**squeeze** is a subset of interpolation.

**SAVE** shows chunk holders, published chunks and holders in the
unload queue. These snapshots can overlap. Each row also shows how many
region records changed in the last window and the combined time spent
preparing the batches. This includes encoding and waiting for I/O after
the region opens. Chunk and entity records are counted separately.
Unchanged data can still take time to encode. The wide display shows
generation queue delay and successful file flushes as counts and total
milliseconds. Both can overlap tick work. The last holder snapshot
persists while the scheduler sleeps.

Compare **DENS final** per job across versions. On this build the
interpolation timer includes the squeeze when the operations run
together. It excluded that work on 01.09 and still excludes it with
the PPU-only path.

In `profile`, the PPU row shows average nanoseconds per sampled call for
the solid fast path, nonpositive-density aquifer calls and non-air writes.
Each category times every 127th call within each chunk. The TTY includes
call and sample counts. A zero can mean the window had no samples.
These times include clock overhead. The **DENS blocks** row measures
the whole placement stage, including the sampled work.

Use the same seed, fresh saves, route, client and settings for timing.
Compare the wait for new chunks, average and maximum tick times, free
memory and stage milliseconds per job across several five-second windows.
Keep verification and profiling runs separate from speed tests.

### Optional SPE interpolation experiment

Build and package **Pumpkin - Density Test** (01.05, `PMDN32604`) separately.
The build tools are listed below.

```sh
python ps3/build.py --density
python3 ps3/package.py --density
```

Boot `ps3/dist/density/EBOOT.ELF` in RPCS3 or install
`ps3/dist/density/Pumpkin-Density.pkg` on custom firmware. This version uses
`/dev_hdd0/data/PUMPKNDEN` for its own configuration and saves. The same
offline LAN defaults apply. The normal server and the 01.04 palette test
keep their own worlds.

While the server is stopped, put one value in `density-mode.txt` in
`PUMPKNDEN` and restart. Plain ASCII digits work in multiMAN.

| Value | Terrain interpolation |
| --- | --- |
| `0` | PPU control in the same executable |
| `1` | Up to one raw SPE |
| `2` or no file | Up to two raw SPEs |
| `verify` | Run two SPEs, compare every on-time output bit for bit and keep the PPU result |

The PPU evaluates the corner samples. For an aligned, full-width 16×16
volume with 4×8×4 cells and at most 512 blocks of height, each free SPE
can interpolate a four-block slice along Z. The generation thread fills
the remaining slices while those jobs run. Each SPE has private DMA
buffers and one outstanding job. Busy workers, partial volumes and
unsupported inputs leave the corresponding work on the PPU.

Each worker tests rounding and layout before startup and checks its first
completed terrain job against Pumpkin's PPU loop. A missing reply at
collection triggers immediate PPU calculation. If the reply arrives during
that calculation it is checked too. Otherwise the worker's buffers stay
reserved until the outstanding reply is drained. A wrong reply, mismatch
or persistent stall disables that worker. Noise sampling at the corners,
block placement, lighting, chunk scheduling and encoding stay on the PPU.

Both **SPE** rows are cumulative. The first shows active workers, completed
slices (`slabs`), replies available on the first poll (`ready`) and completed
slices compared on the PPU (`checked`). The second counts individual density
values used directly or checked, then discarded late jobs and worker
failures. Startup test values are excluded. In `verify` mode expect zero
`used`, matching slab and check counts, and zero failures. In normal SPE
mode `used` should increase while exploring new terrain.

For a hardware comparison, start with a disposable world in `verify` mode.
Join and cross several chunk boundaries. Quit through the PS menu and
check that the saved position survives a restart. Back up the stopped
test server and restore the same starting copy before each timed run.
Alternate `0`, `1` and `2` with the same seed, route and client. Record the
display during login, 30 seconds standing still and a walk into fresh
chunks. Compare tick times, free memory, `interp` time per job and how
long it takes the terrain to appear. Keep the validation run separate
because it duplicates work. RPCS3 timing cannot predict a physical PS3's
speedup.

### Optional SPE palette experiment

The normal build stays on the PPU. To try the experimental encoder with
the tools below, run both commands with `--spe`.

```sh
python ps3/build.py --spe
python3 ps3/package.py --spe
```

Boot `ps3/dist/spe/EBOOT.ELF` in RPCS3 or install
`ps3/dist/spe/Pumpkin-SPE.pkg` on custom firmware. **Pumpkin - SPE Test**
(01.04, `PMSE32604`) installs alongside the normal server. It starts with
its own configuration and world under `/dev_hdd0/data/PUMPKNSPE`. The same
offline LAN defaults apply. To compare an existing save, stop both builds
and copy a backup of the complete data directory into the test directory.

One raw SPE packs indexed 4-bit block sections for outgoing Java chunks.
It reads 4,096 indices by DMA and writes 256 packed longs back. The PPU
waits for each response. The transfer and wait count toward encoding time,
so this experiment can cost more than it saves. Generation, simulation,
saves and chunk limits are unchanged.

The **SPE** row reports cumulative completed sections, average round-trip
time in microseconds and eligible sections handled by the PPU as fallbacks.
The two startup checks are excluded.
Busy requests run on the PPU. A failed startup check, invalid reply or
missing reply disables the worker for that session. A cached chunk may
need no packing.

For a hardware comparison, restore the same backup before each run.
Record the status rows during login, while standing still for 30 seconds
and while walking the same route across a chunk boundary. Check that
`SPE` stays on and the section count rises when new chunks arrive.
Quit through the PS menu and rejoin to check the saved position.

## Build from the repository root

Install Git, Python 3.10+, Rust via rustup, the normal Pumpkin host build
prerequisites and [mold](https://github.com/rui314/mold) on `PATH`.
The tested Windows toolchain used mold 3.0.0 and Rust nightly 2026-12-14.

```sh
rustup toolchain install nightly --component rust-src
python ps3/build.py
```

The build script fetches a pinned
[rust-ps3](https://github.com/ZephyrCodesStuff/rust-ps3/tree/f875f87c46bed6a53b91472650b6900295f7e491)
checkout under `ps3/target/` and builds its packaging tools. The first
build needs internet access for the SDK, Cargo dependencies and Pumpkin's
normal datapack extraction. The separate PS3 workspace has its own lockfile.

For an installable CFW package, run `python3 ps3/package.py` after building
the ELF. This separate step can run in WSL. Set `PS3DEV` to the installation
prefix of [PSL1GHT](https://github.com/ps3dev/PSL1GHT/tree/b457f9554e53d45cc8e475624c3fa0c26200385c/tools).
Its `bin` directory must contain `make_self_npdrm`, `pkg`, `sfo`, `sfo.xml`
and `ICON0.PNG`. The script builds a standard homebrew package directly
from the ELF with title ID `PMPK32604`.

| File | Use |
| --- | --- |
| `ps3/dist/Pumpkin-LAN.pkg` | Homebrew installer for custom firmware |
| `ps3/dist/EBOOT.ELF` | Stripped PowerPC executable for RPCS3 |
| `ps3/dist/EBOOT.BIN` | Homebrew FSELF produced by rust-ps3, also bootable in RPCS3 |
| `ps3/target/pumpkin.elf` | Patched executable with symbols for debugging |

The FSELF requires an environment that accepts homebrew executables.
The original ELF and FSELF were tested in RPCS3 0.0.44-20772 with firmware
4.93, Vulkan and a 1280×720 display. The LAN package (01.01) hosted a
Java client on a physical PS3 with custom firmware. The Terrain display
also ran on a physical Slim.

## How the port works

The stock PS3 Rust target is designed for `no_std`. Pumpkin uses `std`,
Tokio and Rayon. The custom target selects the Unix interfaces in Rust's
standard library using the Linux GNU ABI, with a PS3 vendor and the
big-endian PowerPC64 ELFv1 layout. The Rust code under `src/platform/`
implements the subset used here with CellOS filesystem, socket, timing,
thread and semaphore calls. The executable runs entirely in the guest.

The SDK supplies the entry point, allocator, kernel bindings and RSX
swapchain. Its private build copy omits the panic and memory routines
already supplied by Rust's rebuilt standard library and compiler builtins.
`sprx.toml` adds the two system utility imports used to receive exit requests.
The desktop workspace keeps its regular transports and plugin loaders.
