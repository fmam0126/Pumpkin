"""Cross-compile the upstream dedicated server and link it with devkitPPC."""
import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
BUILD = HERE / "target"
OGC = BUILD / "ogc-rs"
REV = "7b2807c84cc105fe59ce9bdc5796142b111b2c45"
SDK = Path(os.environ.get("DEVKITPRO", "C:/devkitPro" if os.name == "nt" else "/opt/devkitpro"))
PPC = Path(os.environ.get("DEVKITPPC", SDK / "devkitPPC"))
TRIPLE = "powerpc-nintendo-wii"


def run(*args, **kwargs):
    subprocess.run(args, cwd=ROOT, check=True, **kwargs)


def write_changed(path, content):
    if not path.exists() or path.read_text(encoding="utf-8") != content:
        path.write_text(content, encoding="utf-8", newline="\n")


def prepare():
    BUILD.mkdir(exist_ok=True)
    os.environ.update(DEVKITPRO=SDK.as_posix(), DEVKITPPC=PPC.as_posix())
    os.environ["PATH"] = os.pathsep.join((str(PPC / "bin"), str(SDK / "tools/bin"), os.environ["PATH"]))
    if not shutil.which("powerpc-eabi-gcc"):
        sys.exit("Install devkitPPC and set DEVKITPRO and DEVKITPPC.")
    headers = subprocess.check_output(["powerpc-eabi-gcc", "-print-file-name=include"], text=True).strip()
    os.environ["BINDGEN_EXTRA_CLANG_ARGS"] = f'-isystem"{headers}"'
    clang = BUILD / "clang/clang/native"
    if (clang / "libclang.dll").exists():
        os.environ.setdefault("LIBCLANG_PATH", str(clang))
        os.environ.setdefault("CLANG_VERSION", "18.1.1")
    if not (OGC / ".git").is_dir():
        run("git", "init", "-q", OGC)
    head = subprocess.run(["git", "-C", OGC, "rev-parse", "--verify", "--quiet", "HEAD"],
                          capture_output=True, text=True).stdout.strip()
    if head != REV:
        run("git", "-C", OGC, "fetch", "--depth=1", "https://github.com/rust-wii/ogc-rs", REV)
        run("git", "-C", OGC, "checkout", "--detach", REV)

    # Keep ogc-rs's video, console and bindings. std supplies the allocator and
    # panic runtime. The final GCC link owns the native archives and their order.
    write_changed(OGC / "src/lib.rs", """#![no_std]
#![feature(slice_ptr_get, atomic_ptr_null, pointer_is_aligned_to)]
extern crate alloc;
pub use ogc_sys as ffi;
pub mod console;
pub mod error;
pub mod utils;
pub mod video;
pub use error::{OgcError, Result};
""")
    for name in ("Cargo.toml", "ogc-sys/Cargo.toml", "ogc-sys/build.rs"):
        source = subprocess.check_output(["git", "-C", OGC, "show", f"HEAD:{name}"], text=True, encoding="utf-8")
        source = source.replace('"=0.2.189"', '"0.2.191"')
        source = re.sub(r'(?m)^\s*println!\("cargo:rustc-link-lib=.*?;\n', '', source)
        write_changed(OGC / name, source)


def rust(target, lto):
    flags = ["--release", "--target-dir", target, "--target", HERE / f"{TRIPLE}.json",
             "-Zjson-target-spec", "-Zbuild-std=std,panic_abort"]
    if lto:
        os.environ["CARGO_PROFILE_RELEASE_LTO"] = "fat"
        flags.append("-Zbuild-std-features=")
    if (HERE / "Cargo.lock").exists():
        flags.append("--locked")
    run("cargo", "+nightly", "build", "--manifest-path", HERE / "Cargo.toml", *flags)


def linker_script(output, lto):
    lib = PPC / "powerpc-eabi/lib"
    header = (lib / "rvl.ld").read_text()
    common = (lib / "libogc_common.ld").read_text()
    if ("INCLUDE libogc_common.ld" not in header or "__Arena2Lo" not in header
            or ".rodata : {" not in common or "PROVIDE_HIDDEN( __Arena1Lo" not in common):
        sys.exit("Unsupported devkitPPC linker script. Check the Wii memory layout.")
    # Place code in MEM1. Keep writable data, BSS and the newlib heap in MEM2.
    # Use the installed SDK's boot stub, small-data sections and IOS limits.
    header = re.sub(r"PROVIDE_HIDDEN\( __Arena2Lo.*?;", "", header)
    # Rust std includes an init-array slot for Unix argv. Keep the slot with
    # other data so it cannot become an unaligned orphan after the DOL text.
    common = common.replace("*(.data1)", "*(.data1)\n\t\t*(.init_array .init_array.*)")
    split = ".rodata : {"
    if lto:
        # The optimized code leaves enough room in MEM1 for read-only data.
        # This recovers about 7 MiB for the server's heap in MEM2.
        split = ".sdata2 : ALIGN_WITH_INPUT {"
        if split not in common or "} :data = 0" not in common:
            sys.exit("Unsupported libogc read-only data layout.")
        common = common.replace("} :data = 0", "    . = ALIGN(32);\n\t} :text = 0", 1)
    common = common.replace(split, """
    PROVIDE_HIDDEN(__Arena1Lo = ALIGN(32));
    ASSERT(. <= 0x81800000, "Pumpkin image exceeds MEM1")
    . = 0x90002000;
    """ + split)
    common = common.replace("PROVIDE_HIDDEN( __Arena1Lo", "PROVIDE_HIDDEN( __Arena2Lo")
    common = common.replace("PROVIDE_HIDDEN( __Arena1Hi", """
    ASSERT(__Arena2Lo < __Arena2Hi, "Pumpkin data reaches IOS memory")
    PROVIDE_HIDDEN( __Arena1Hi""")
    script = output / "wii.ld"
    write_changed(script, header.replace("INCLUDE libogc_common.ld", common))
    return script


def link(target, output, lto):
    archive = target / TRIPLE / "release/libpumpkin_wii.a"
    if not archive.exists():
        sys.exit(f"Missing {archive}. Build once without --link-only first.")
    output.mkdir(parents=True, exist_ok=True)
    obj = []
    cpu = ["-mrvl", "-mcpu=750", "-meabi", "-mhard-float"]
    for source in sorted((HERE / "native").glob("*.c")):
        dest = output / (source.stem + ".o")
        run("powerpc-eabi-gcc", *cpu, "-std=gnu11", "-Os", "-Wall", "-Wextra",
            "-ffunction-sections", "-fdata-sections", "-I", SDK / "libogc/include",
            "-c", source, "-o", dest)
        obj.append(dest)
    # Redirect only Rust references. In particular libfat itself must keep
    # using newlib's native file flags, stat structure and errno values.
    syms = subprocess.check_output(["powerpc-eabi-nm", "-g", "--defined-only", *obj], text=True)
    redirects = output / "redirects.txt"
    write_changed(redirects, "".join(f"{name} abi_{name}\n" for name in
                                    sorted(re.findall(r" T abi_(\w+)", syms))))
    rustlib = output / "server.a"
    stamp = output / "server-input.txt"
    metadata = archive.stat()
    key = (f"{archive.resolve()}\n{metadata.st_mtime_ns} {metadata.st_size}\n"
           + redirects.read_text(encoding="utf-8"))
    if not rustlib.exists() or not stamp.exists() or stamp.read_text(encoding="utf-8") != key:
        temp = output / "server.tmp.a"
        run("powerpc-eabi-objcopy", "--redefine-syms", redirects, archive, temp)
        temp.replace(rustlib)
        write_changed(stamp, key)
    elf = output / "pumpkin.elf"
    run("powerpc-eabi-gcc", *cpu, "-T", linker_script(output, lto), "-o", elf, *obj, rustlib, "-L", SDK / "libogc/lib/wii",
        "-Wl,--start-group", "-lfat", "-logc", "-lsysbase", "-lc", "-lm", "-lgcc",
        "-Wl,--end-group", "-Wl,-z,noexecstack", f"-Wl,-Map,{output / 'pumpkin.map'}")
    run("powerpc-eabi-size", elf)
    run("elf2dol", elf, output / "boot.dol")
    print(f"Built {output / 'boot.dol'}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--link-only", action="store_true", help="Reuse the Rust archive for native-only changes")
    parser.add_argument("--lto", action="store_true", help="Use whole-program optimization and a separate build cache")
    args = parser.parse_args()
    prepare()
    target = BUILD / "size" if args.lto else ROOT / "target"
    output = BUILD / "lto" if args.lto else BUILD
    if not args.link_only:
        rust(target, args.lto)
    link(target, output, args.lto)
