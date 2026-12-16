"""Create one Homebrew Channel DOL containing the existing linked server."""
import argparse
import hashlib
import shutil
import struct
import zipfile
import zlib

from build import BUILD, HERE, OGC, ROOT, SDK, TRIPLE, prepare, run

LOADER = HERE / "loader"
TARGET = BUILD / "loader"
START = 0x80004000
MAX_END = 0x8132FBE0
SCRATCH = 0x91C00000


def payload(dol):
    # Only pack the two known segments of this build. Its devkitPPC entry
    # point will clear BSS after both initialized sections have been restored.
    fields = struct.unpack_from(">57I", dol)
    bss, bss_size, entry = fields[54:57]
    sections = [(addr, size, offset) for addr, size, offset in
                zip(fields[18:36], fields[36:54], fields[:18]) if size]
    if (len(sections) != 2 or entry != 0x80003F00 or sections[0][0] != entry
            or sections[1][0] != 0x90002000 or bss < sections[1][0] + sections[1][1]
            or bss + bss_size > SCRATCH):
        raise ValueError("Unexpected server DOL layout")
    result = bytearray()
    for (address, size, offset), limit in zip(sections, (0x81800000, SCRATCH)):
        if address + size > limit or offset < 256 or offset + size > len(dol):
            raise ValueError("Invalid or oversized section in server DOL")
        packed = zlib.compress(dol[offset:offset + size], level=9)
        result.extend(struct.pack(">II", size, len(packed)))
        result.extend(packed)
    return result


def pack(output):
    raw = output / "boot.dol"
    if not raw.exists():
        raise SystemExit(f"Build {raw} first with wii/build.py")
    work = output / "packed"
    work.mkdir(exist_ok=True)
    (work / "payload.bin").write_bytes(payload(raw.read_bytes()))

    run("cargo", "+nightly", "build", "--manifest-path", LOADER / "Cargo.toml",
        "--target-dir", TARGET, "--release", "--locked", "--target", HERE / f"{TRIPLE}.json",
        "-Zjson-target-spec", "-Zbuild-std=core,compiler_builtins",
        "-Zbuild-std-features=compiler-builtins-mem")
    run("powerpc-eabi-objcopy", "-I", "binary", "-O", "elf32-powerpc", "-B", "powerpc",
        "--rename-section", ".data=.payload,alloc,load,readonly,data,contents",
        work / "payload.bin", work / "payload.o")
    run("powerpc-eabi-gcc", "-mcpu=750", "-c", LOADER / "boot.S", "-o", work / "boot.o")
    run("powerpc-eabi-ld", "-T", LOADER / "boot.ld", "--gc-sections", "-z", "noexecstack",
        "-o", work / "loader.elf", work / "boot.o", work / "payload.o",
        TARGET / TRIPLE / "release/libpumpkin_wii_loader.a", "-L", SDK / "libogc/lib/wii", "-logc")
    run("powerpc-eabi-objcopy", "-O", "binary", work / "loader.elf", work / "loader.bin")
    body = (work / "loader.bin").read_bytes()
    if not body or len(body) % 32 or START + len(body) > MAX_END:
        raise ValueError("Loader does not fit in the Homebrew Channel load area")
    header = bytearray(256)
    for offset, value in ((0, 256), (0x48, START), (0x90, len(body)), (0xE0, START)):
        struct.pack_into(">I", header, offset, value)
    boot = work / "boot.dol"
    boot.write_bytes(header + body)
    print(f"Packed {boot} ({boot.stat().st_size:,} bytes)")
    return boot


def bundle(boot):
    dist = HERE / "dist"
    app = dist / "apps/pumpkin"
    app.mkdir(parents=True, exist_ok=True)
    files = {
        "boot.dol": boot,
        "meta.xml": HERE / "meta.xml",
        "README.md": HERE / "README.md",
        "LICENSE": ROOT / "LICENSE",
        "ogc-rs-LICENSE": OGC / "LICENSE",
    }
    archive = dist / "Pumpkin-Wii.zip"
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as package:
        for name, source in files.items():
            shutil.copyfile(source, app / name)
            package.write(app / name, f"apps/pumpkin/{name}")
    hashes = "".join(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  "
                     f"{path.relative_to(dist).as_posix()}\n" for path in (app / "boot.dol", archive))
    (dist / "SHA256SUMS").write_text(hashes, encoding="ascii", newline="\n")
    print(f"SD bundle: {archive}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lto", action="store_true", help="Pack the optimized build")
    parser.add_argument("--dist", action="store_true", help="Write the SD directory and zip under wii/dist")
    args = parser.parse_args()
    prepare()
    image = pack(BUILD / "lto" if args.lto else BUILD)
    if args.dist:
        bundle(image)
