# Pumpkin for Nintendo Wii

This experimental port boots the [upstream Pumpkin dedicated server](https://github.com/Pumpkin-MC/Pumpkin/tree/8d4f979068807828053680a34fe4d7dac35c8483) on the Wii CPU. The TV shows Pumpkin's console. There is no game client on the Wii. The server, Java protocol, world generator, tick loop and save code come from the Pumpkin crates in this checkout.

## Run in Dolphin

Open the packaged `apps/pumpkin/boot.dol` with a writable emulated Wii SD card inserted. Dolphin's **Stop** action sends a power event. Allow the server to finish its save before closing the emulator. A second stop can interrupt the save.

On Windows, the launcher below sets up a separate Dolphin user directory and SD image. Run the commands in this guide from the repository root. Supply the path to your Dolphin executable.

```powershell
.\wii\dolphin.ps1 -Dolphin 'C:\Dolphin\Dolphin.exe'
```

The launcher uses `wii/dist/apps/pumpkin/boot.dol` by default. Pass `-Image` to select another build. The private profile defaults to `wii/target/dolphin`. Keep its `WiiSD.raw` to reuse your world. This launcher does not change your main Dolphin profile. Wait for **Server is now running** and connect from the same PC using Java Edition 26.4 (protocol 778) at `127.0.0.1:25565`.

## SD card

Extract `Pumpkin-Wii.zip` at the root of a writable FAT32 SD card. The Homebrew Channel entry is `sd:/apps/pumpkin/boot.dol`. On a physical Wii, configure the Wii network first. Press **RESET** to request a save and exit. Hardware has not been verified.

| SD path | Contents |
| --- | --- |
| `sd:/pumpkin/pumpkin.toml` | Configuration written on the first successful mount |
| `sd:/pumpkin/console.log` | Unwrapped server output appended across boots |
| `sd:/pumpkin/world/` | Level metadata, backup, player data, dimensions and region files |

The Wii console is output only. The SD card must remain inserted while the server runs. Back up any existing world before trying the port. If the TV shows `Cannot mount writable sd:/pumpkin`, stop the emulator, enable a writable Wii SD card and boot again. Pumpkin waits at the error screen without starting the Java listener.

## Wii defaults and limits

- The server uses **offline Java login without authentication or encryption**. The first boot binds to loopback. To connect from another machine on a trusted private network, stop Pumpkin and set `address` under `[networking.java]` to the server's IPv4 address and port. Leave the generated offline settings in place. Anyone who can connect can choose a player name. Do not expose this port to the internet.
- The first configuration allows one player and disables packet compression. The Wii build uses a view and simulation distance of two chunks, one Overworld, one Tokio worker, one global Rayon worker and one chunk I/O worker. New Wii worlds use Pumpkin's built-in flat preset. Existing worlds retain their generator. Normal terrain generation exhausted memory during the Dolphin player test, including with whole-program optimization. Start with a new world or a copy of a flat save.
- The build omits Bedrock transport, TLS login, Wasm plugins, interactive standard input, update checks, telemetry, LAN announcements and management services. The normal upstream startup banner still lists both protocol versions. Only the Java listener starts.
- This is experimental homebrew. A successful Dolphin test does not establish hardware compatibility, performance over long sessions or support for every gameplay feature.

## Build

The tested Windows setup used devkitPPC GCC 16.2.0, libogc 3.2.1, libfat, `elf2dol`, Git, Python 3.14, rustup and Rust nightly 1.102.0-nightly (`a27f10be2`). Install [devkitPro's Wii development tools](https://devkitpro.org/wiki/Getting_Started) and the native Rust build tools for your host. Set `DEVKITPRO` and `DEVKITPPC` if the SDK is outside `C:/devkitPro` or `/opt/devkitpro`. A first build needs network access for the pinned ogc-rs checkout, Cargo dependencies and Pumpkin's normal build inputs.

```powershell
rustup toolchain install nightly --component rust-src
python -m pip install --target wii/target/clang --no-deps libclang==18.1.1
python wii/build.py --lto
python wii/pack.py --lto --dist
```

The private libclang install is optional if bindgen already has a working `LIBCLANG_PATH`. The optimized build takes longer but leaves more heap for Pumpkin. For a faster iteration, omit `--lto` from **both** commands. Use `--link-only` on the build command after changes limited to the native C code or linker script.

| Output | Purpose |
| --- | --- |
| `wii/dist/Pumpkin-Wii.zip` | SD bundle including Homebrew Channel metadata |
| `wii/dist/apps/pumpkin/boot.dol` | Self-contained compressed Wii executable |
| `wii/dist/SHA256SUMS` | Checksums for the DOL and zip |
| `wii/target/lto/boot.dol` | Direct two-bank executable for Dolphin |
| `wii/target/lto/pumpkin.elf` | Linked ELF with symbols for diagnostics |

Without `--lto`, the direct executable and ELF are in `wii/target`. The Wii crate has its own manifest and lockfile. Normal desktop builds use the root workspace as before.

## Reproduce the Dolphin checks

```powershell
.\wii\dolphin.ps1 -Dolphin 'C:\Dolphin\Dolphin.exe' -Image .\wii\dist\apps\pumpkin\boot.dol -Verify
```

This launches the visible console twice on the same new SD image. On each boot the script checks that the Dolphin process owns the Java port, requests a status response, verifies a separate ping and pong, and requests an orderly shutdown. The SD checker compares the seed, Overworld clock and SHA-256 of the previous save with the new backup. Inspect `Dump/Frames/framedump_1.png` in the printed test directory for the rendered console.

For the player test, build the included host-side example and pass it to the launcher. Pumpkin's headless client logs in on both boots, walks one block and receives terrain each time. On the first boot it stays connected to answer two keep-alive requests. After each stop, the checker reads the player position and terrain regions from the SD image. It checks that the second move started from the first saved position. Use the generated one-player configuration with compression disabled.

```powershell
cargo +stable build --locked -p pumpkin-headless-client-bot --example wii
.\wii\dolphin.ps1 -Dolphin 'C:\Dolphin\Dolphin.exe' -Image .\wii\dist\apps\pumpkin\boot.dol -Verify -Bot .\target\debug\examples\wii.exe
```

While the server is running, `python wii/ping.py` checks a status request and pong. Use `--wait-empty` between rapid logins on the one-player server. Pumpkin can still be saving after the TCP connection closes, and an immediate reconnect can load an earlier position.

After Dolphin exits, `python wii/verify_sd.py path/to/WiiSD.raw` prints the SD console log. Add `--path pumpkin/world` to list the world directory or `--verify` to check an orderly save. The reader is for Dolphin's unpartitioned FAT32 images.

## Port architecture

- `src/lib.rs` uses [ogc-rs](https://github.com/rust-wii/ogc-rs/tree/7b2807c84cc105fe59ce9bdc5796142b111b2c45) for video and console setup. It installs the tracing writer before entering `pumpkin::dedicated_server::run`. The build prepares the video, console, utility and binding modules in the ignored build directory. Rust std supplies the allocator and panic runtime. The final SDK link supplies the native libraries.
- The custom big-endian PowerPC target selects Rust std's 32-bit Linux ABI for the interfaces needed by Pumpkin and Tokio. It produces a bare-metal executable linked with devkitPPC. No Linux kernel, host server or network bridge is needed. Only the Rust archive's references are redirected to the platform adapters in `native/`. They map filesystem operations to libfat, TCP to Wii IOS, and threading and timers to libogc. Unsupported desktop operations report errors. Random seeds come from the Wii timer and are unsuitable for cryptography.
- The direct build places code in MEM1 and writable data and the heap in MEM2. The optimized build also fits the read-only section into MEM1. The [Homebrew Channel loader](https://github.com/fail0verflow/hbc/blob/master/channel/channelapp/source/loader_reloc.c) checks section addresses against its [load limits](https://github.com/fail0verflow/hbc/blob/master/channel/channelapp/config.h). The packer puts a small first stage and compressed data inside that range. The first stage moves the decoder and payload into spare MEM2, checks both zlib streams as it restores the original sections and hands control to the server's libogc entry point.
