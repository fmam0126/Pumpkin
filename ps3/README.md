# Pumpkin on PlayStation 3

This builds the existing Pumpkin dedicated server for the Cell PPU. The PS3
window shows the server log. Join from a separate Java Edition client to play.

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
4. In **Minecraft Java Edition 26.4** on a PC on the same network, choose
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
3. Wait for `Server is now running`. Connect from **Java Edition 26.4** on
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
  completed ticks.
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

The PS3 release uses `opt-level = 2` for `pumpkin-world`, `pumpkin-util`,
`pumpkin-core` and `pumpkin-protocol`. The other crates keep `z` to limit
executable size. The desktop profile is unchanged.

### Optional SPE terrain experiment

**Pumpkin - Terrain 1.07** (`PMGN32605`) keeps its configuration and world in
`/dev_hdd0/data/PUMPKN107`. It can coexist with 01.06 (`PMGN32604`), whose
data remains in `PUMPKNGEN`. Use the trusted LAN setup above.

```sh
python ps3/build.py --terrain
python3 ps3/package.py --terrain
```

Open `ps3/dist/terrain-107/EBOOT.ELF` in RPCS3 or install
`ps3/dist/terrain-107/Pumpkin-Terrain-107.pkg` on custom firmware.

1. Launch without a mode file. Join and walk into new terrain. The first
   two **SPE** rows track interpolation. **noise 2** and **blocks 1** mean
   the other three workers started. Verify that checked counts rise,
   used counts stay zero and there are no failures.
2. Quit and let Pumpkin save. Use multiMAN to create
   `/dev_hdd0/data/PUMPKN107/density-mode.txt` containing just `all` in
   plain text. Relaunch and explore more new terrain. Used counts should
   rise after the first checks. A saved area may only exercise packing.
3. If a worker fails, take a photo of the counters, quit and change the
   file to `0`. Removing it restores verification.

| File contents | SPE work |
| --- | --- |
| No file or `verify` | Check every timely result from all stages and keep the PPU output |
| `all` | Use all five workers with every stage below enabled |
| `both` | Interpolation, four-plane limit noise and initial block decisions |
| `surface` | `both` plus surface noise, stone depths and fluid heights |
| `climate` | `both` plus temperature, humidity and continentalness |
| `light` | `both` plus initial skylight and opacity |
| `pack` | `both` plus indexed block palette packing |
| `noise` or `blocks` | Interpolation plus only the named part of `both` |
| `1` or `2` | Interpolation with the chosen number of workers |
| `0` | PPU only |

Two SPEs interpolate density slabs. Two more evaluate four of five Z
planes of the low and high 16-octave limit fields. The PPU prepares the
coordinates, samples the fifth planes and main field, and blends them.
Each noise SPE retains its tables until the permutations change. A
limit-field hit skips a 32 KiB transfer. The same workers can sample
half a surface grid or half a batch of shifted climate coordinates while
the PPU computes the rest. Biome selection stays on the PPU.

The fifth SPE selects guaranteed solid or air states in up to twelve
of sixteen Z planes. It scans alternate surface strips for stone depths
and fluid heights, skipping the empty rows above each strip. The same
64 KiB table of block properties supplies opacity for the top eight
blocks of eligible center skylight columns. This worker also packs the
first 192 network longs in block sections with 4 to 8 bits per index.
The PPU handles ores, aquifers, material rules, all world writes,
shape-dependent or deeper skylight, propagation between chunks and
the packing tail. Special surface columns that may change during
generation use Pumpkin's normal scan.

The counts are cumulative. Paired counters show used/checked surface
samples, depth columns, climate samples, skylight columns and packed
sections. Noise counts limit-field samples and blocks counts definite
choices. On wide displays the tables row shows cache hits/uploads for
limit noise and for surface and climate combined. The TTY also reports
each climate field and palette width separately.

Busy workers leave work on the PPU. A late result is discarded and its
buffers remain reserved until the matching reply. A mismatch, invalid
result, wrong token or stall disables the worker. Active modes check
the first usable result for each task on each worker, including each
palette width and each new set of permutation tables. Only verification
checks every timely reply.

Use identical fresh saves, seeds, routes, clients and settings for timing.
Compare the wait for new chunks, average and maximum tick times, free
memory and stage milliseconds per job over several five-second windows.
Use active modes for timing. Verification also runs the PPU reference.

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
Java client on a physical PS3 with custom firmware. The performance display
still needs a physical PS3 check.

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
