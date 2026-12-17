"""Package the built Pumpkin ELF for the PS3 XMB with PSL1GHT."""

import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import xml.etree.ElementTree as ET

DIST = Path(__file__).resolve().parent / "dist"
TOOLS = Path(os.environ.get("PS3DEV", "/usr/local/ps3dev")) / "bin"
TITLE_ID = "PMPK32604"
CONTENT_ID = f"UP0001-{TITLE_ID}_00-PUMPKINPS3000001"


def main():
    elf = DIST / "EBOOT.ELF"
    if not elf.is_file():
        raise SystemExit("Build EBOOT.ELF with ps3/build.py first.")
    if not (TOOLS / "sfo.xml").is_file():
        raise SystemExit("Set PS3DEV to the prefix containing the PSL1GHT packaging tools.")

    with tempfile.TemporaryDirectory(dir=DIST) as tmp:
        work = Path(tmp)
        root = work / "game"
        files = root / "USRDIR"
        files.mkdir(parents=True)
        shutil.copyfile(TOOLS / "ICON0.PNG", root / "ICON0.PNG")
        sfo = ET.parse(TOOLS / "sfo.xml")
        sfo.find("value[@name='APP_VER']").text = "01.02"
        sfo.write(work / "sfo.xml", encoding="utf-8", xml_declaration=True)
        subprocess.run(
            [
                TOOLS / "sfo", "--title", "Pumpkin - LAN Server", "--appid", TITLE_ID,
                "-f", work / "sfo.xml", root / "PARAM.SFO",
            ],
            check=True,
        )
        subprocess.run(
            [TOOLS / "make_self_npdrm", elf, files / "EBOOT.BIN", CONTENT_ID],
            check=True,
            stdout=subprocess.DEVNULL,
        )

        # CFW accepts the native homebrew PKG. package_finalize changes the
        # format flag without regenerating the corresponding header digest.
        package = work / "Pumpkin-LAN.pkg"
        subprocess.run(
            [TOOLS / "pkg", "--contentid", CONTENT_ID, str(root) + os.sep, package],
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
        output = DIST / package.name
        package.replace(output)
        print(f"Built {output}")


if __name__ == "__main__":
    main()
