"""Package the built Pumpkin ELF for the PS3 XMB with PSL1GHT."""

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import xml.etree.ElementTree as ET

DIST = Path(__file__).resolve().parent / "dist"
TOOLS = Path(os.environ.get("PS3DEV", "/usr/local/ps3dev")) / "bin"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    experiment = parser.add_mutually_exclusive_group()
    experiment.add_argument("--spe", action="store_true", help="Package the SPE palette test")
    experiment.add_argument("--density", action="store_true", help="Package the standalone SPE interpolation test")
    experiment.add_argument("--terrain", action="store_true", help="Package the server with SPE terrain workers")
    args = parser.parse_args()
    if args.terrain:
        dist, title_id, version = DIST / "terrain-112", "PMGN32610", "01.12"
        title, filename = "Pumpkin - Terrain 1.12", "Pumpkin-Terrain-112.pkg"
    elif args.density:
        dist, title_id, version = DIST / "density", "PMDN32604", "01.05"
        title, filename = "Pumpkin - Density Test", "Pumpkin-Density.pkg"
    elif args.spe:
        dist, title_id, version = DIST / "spe", "PMSE32604", "01.04"
        title, filename = "Pumpkin - SPE Test", "Pumpkin-SPE.pkg"
    else:
        dist, title_id, version = DIST, "PMPK32604", "01.03"
        title, filename = "Pumpkin - LAN Server", "Pumpkin-LAN.pkg"
    content_id = f"UP0001-{title_id}_00-PUMPKINPS3000001"
    elf = dist / "EBOOT.ELF"
    if not elf.is_file():
        raise SystemExit(f"Build {elf} first.")
    if not (TOOLS / "sfo.xml").is_file():
        raise SystemExit("Set PS3DEV to the prefix containing the PSL1GHT packaging tools.")

    with tempfile.TemporaryDirectory(dir=dist) as tmp:
        work = Path(tmp)
        root = work / "game"
        files = root / "USRDIR"
        files.mkdir(parents=True)
        shutil.copyfile(TOOLS / "ICON0.PNG", root / "ICON0.PNG")
        sfo = ET.parse(TOOLS / "sfo.xml")
        sfo.find("value[@name='APP_VER']").text = version
        sfo.write(work / "sfo.xml", encoding="utf-8", xml_declaration=True)
        subprocess.run(
            [
                TOOLS / "sfo", "--title", title, "--appid", title_id,
                "-f", work / "sfo.xml", root / "PARAM.SFO",
            ],
            check=True,
        )
        subprocess.run(
            [TOOLS / "make_self_npdrm", elf, files / "EBOOT.BIN", content_id],
            check=True,
            stdout=subprocess.DEVNULL,
        )

        # CFW accepts the native homebrew PKG. package_finalize changes the
        # format flag without regenerating the corresponding header digest.
        package = work / filename
        subprocess.run(
            [TOOLS / "pkg", "--contentid", content_id, str(root) + os.sep, package],
            check=True,
        )
        # PSL1GHT's pkg can exit successfully after a short write.
        with package.open("rb") as stream:
            header = stream.read(128)
            digest = stream.read(16)
        if (
            header[:8] != b"\x7fPKG\x00\x00\x00\x01"
            or int.from_bytes(header[20:24], "big") != 4  # Icon, SFO, USRDIR and EBOOT
            or int.from_bytes(header[24:32], "big") != package.stat().st_size
            or hashlib.sha1(header).digest()[3:19] != digest
        ):
            raise SystemExit("Invalid or incomplete PS3 package. Check the tools and free space.")
        output = dist / package.name
        package.replace(output)
        print(f"Built {output}")


if __name__ == "__main__":
    main()
