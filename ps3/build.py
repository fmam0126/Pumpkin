"""Build Pumpkin for the Cell PPU and package it with rust-ps3."""

import argparse
from pathlib import Path
import shutil
import subprocess
import sys

HERE = Path(__file__).resolve().parent
TARGET = HERE / "target"
SDK = TARGET / "rust-ps3"
REV = "f875f87c46bed6a53b91472650b6900295f7e491"
TRIPLE = "powerpc64-sony-ps3"
DIST = HERE / "dist"


def run(*command):
    subprocess.run(command, cwd=HERE, check=True)


def rust_objcopy():
    rustc = ["rustc", "+nightly", "--print"]
    sysroot = subprocess.check_output([*rustc, "sysroot"], text=True).strip()
    host = subprocess.check_output([*rustc, "host-tuple"], text=True).strip()
    name = "rust-objcopy.exe" if sys.platform == "win32" else "rust-objcopy"
    return Path(sysroot) / "lib/rustlib" / host / "bin" / name


def prepare():
    if not shutil.which("mold"):
        sys.exit("Install mold and put its bin directory on PATH.")
    if not (SDK / ".git").is_dir():
        run("git", "init", "-q", SDK)
    head = subprocess.run(
        ["git", "-C", SDK, "rev-parse", "--verify", "--quiet", "HEAD"],
        capture_output=True, text=True,
    ).stdout.strip()
    if head != REV:
        run("git", "-C", SDK, "fetch", "--depth=1",
            "https://github.com/ZephyrCodesStuff/rust-ps3.git", REV)
        run("git", "-C", SDK, "checkout", "--detach", REV)

    # std owns panics and compiler_builtins supplies the memory intrinsics.
    # Use the SDK's allocator, entry point, kernel bindings and RSX as-is.
    name = "crates/ps3/src/lib.rs"
    source = subprocess.check_output(
        ["git", "-C", SDK, "show", f"HEAD:{name}"], encoding="utf-8"
    )
    source = source.replace("pub mod panic;", "").replace("pub mod mem;", "")
    path = SDK / name
    if path.read_text(encoding="utf-8") != source:
        path.write_text(source, encoding="utf-8", newline="\n")
    imports = SDK / "crates/ps3/sprx.toml"
    contents = (HERE / "sprx.toml").read_bytes()
    if not imports.exists() or imports.read_bytes() != contents:
        imports.write_bytes(contents)
    for tool in ("moldier", "moldiest"):
        run("cargo", "+nightly", "build", "--locked", "--manifest-path",
            SDK / "tools" / tool / "Cargo.toml", "--target-dir", SDK / "target")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--link-only", action="store_true", help="Reuse the compiled archive")
    experiment = parser.add_mutually_exclusive_group()
    experiment.add_argument("--spe", action="store_const", dest="variant", const="spe",
                            help="Build the experimental SPE palette encoder")
    experiment.add_argument("--density", action="store_const", dest="variant", const="density",
                            help="Build the asynchronous SPE terrain experiment")
    experiment.add_argument("--terrain", action="store_const", dest="variant", const="terrain",
                            help="Build the five-worker SPE terrain experiment")
    args = parser.parse_args()
    # A link-only rebuild must never pick up the previous title's save path.
    variant = "terrain-109" if args.variant == "terrain" else args.variant or ""
    target = TARGET / variant
    dist = DIST / variant
    archive = target / TRIPLE / "release/libpumpkin_ps3.a"
    if args.link_only and not archive.is_file():
        sys.exit("Build this variant without --link-only first.")
    prepare()
    if not args.link_only:
        run("cargo", "+nightly", "build", "--locked", "--release", "--target-dir", target, "--target",
            HERE / f"{TRIPLE}.json", "-Zjson-target-spec", "-Zbuild-std=std,panic_abort",
            "-Zbuild-std-features=compiler-builtins-mem",
            *(["--features", args.variant] if args.variant else []))
    elf = target / "pumpkin.elf"
    run("mold", "-m", "elf64ppc", "--image-base=0x10000", "-e", "_start", "--no-rosegment",
        "-z", "separate-loadable-segments", "-z", "norelro", "-Bstatic", "--gc-sections",
        "-u", "_start", "-u", "sys_process_param", "-u", "sys_proc_prx_param",
        "--undefined-glob=*_prx_header", "--undefined-glob=*_fnid_table",
        "--undefined-glob=*_name", "--undefined-glob=*_fstub_table", "-o", elf, archive)
    tools = SDK / "target/debug"
    objcopy = rust_objcopy()
    # Each 24-byte ELFv1 descriptor ends with moldier's compact CellOS pair.
    # Boot through the pair so _start retains the same OPD layout as every
    # other function. RPCS3 can then recognize the whole table.
    run(objcopy, "--change-start=16", elf)
    run(tools / "moldier", "patch", elf)
    stripped = target / "EBOOT.ELF"
    run(objcopy, "--strip-all", elf, stripped)
    run(tools / "moldiest", stripped, target / "EBOOT.BIN")
    dist.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(stripped, dist / "EBOOT.ELF")
    shutil.copyfile(target / "EBOOT.BIN", dist / "EBOOT.BIN")
    print(f"Built {dist / 'EBOOT.ELF'} for RPCS3 and {dist / 'EBOOT.BIN'} for PS3.")


if __name__ == "__main__":
    main()
