"""Read Dolphin's unpartitioned FAT32 card after it closes, without mounting it."""
import argparse
import gzip
import hashlib
import json
import math
from pathlib import Path
import struct
import sys
import uuid


class Fat32:
    def __init__(self, image):
        self.image = image
        header = image.read(512)
        sector, sectors, reserved, copies = struct.unpack_from("<HBHB", header, 11)
        fat_size, = struct.unpack_from("<I", header, 36)
        self.root, = struct.unpack_from("<I", header, 44)
        if header[510:] != b"\x55\xaa" or not sector or not sectors or not fat_size:
            raise ValueError("Expected an unpartitioned FAT32 image from Dolphin")
        self.cluster_size = sectors * sector
        self.fat = sector * reserved
        self.data = self.fat + copies * fat_size * sector
        self.limit = (image.seek(0, 2) - self.data) // self.cluster_size + 2

    def chain(self, cluster):
        seen = set()
        while cluster < 0x0ffffff8:
            if not 2 <= cluster < self.limit or cluster in seen:
                raise ValueError(f"Invalid cluster chain at {cluster}")
            seen.add(cluster)
            self.image.seek(self.data + (cluster - 2) * self.cluster_size)
            yield self.image.read(self.cluster_size)
            self.image.seek(self.fat + 4 * cluster)
            cluster = int.from_bytes(self.image.read(4), "little") & 0x0fffffff

    def directory(self, cluster):
        long_name = b""
        for block in self.chain(cluster):
            for start in range(0, len(block), 32):
                entry = block[start:start + 32]
                if entry[0] == 0:
                    return
                if entry[0] == 0xe5:
                    long_name = b""
                    continue
                if entry[11] == 15:
                    long_name = entry[1:11] + entry[14:26] + entry[28:32] + long_name
                    continue
                base = entry[:8].rstrip()
                ext = entry[8:11].rstrip()
                short = base + (b"." + ext if ext else b"")
                name = (long_name.decode("utf-16le", errors="replace").split("\0")[0]
                        if long_name else short.decode("ascii", errors="replace"))
                long_name = b""
                high, = struct.unpack_from("<H", entry, 20)
                low, size = struct.unpack_from("<HI", entry, 26)
                if not entry[11] & 8 and name not in (".", ".."):
                    yield name, high << 16 | low, size, bool(entry[11] & 16)

    def lookup(self, path):
        cluster = self.root
        for part in path.strip("/").split("/"):
            match = next((e for e in self.directory(cluster) if e[0].lower() == part.lower()), None)
            if not match:
                raise FileNotFoundError(path)
            _, cluster, size, is_dir = match
        return cluster, size, is_dir

    def read(self, path):
        cluster, size, is_dir = self.lookup(path)
        if is_dir:
            raise IsADirectoryError(path)
        if size > 16 * 1024 * 1024:
            raise ValueError("File too large for this diagnostic")
        data = bytearray()
        if size:
            for block in self.chain(cluster):
                data.extend(block)
                if len(data) >= size:
                    break
        if len(data) < size:
            raise ValueError(f"Truncated file {path}")
        return bytes(data[:size])


def nbt_long(data, name):
    # Pumpkin writes these two named TAG_Long fields in separate files.
    marker = b"\x04" + struct.pack(">H", len(name)) + name
    offset = data.find(marker)
    if offset < 0:
        raise ValueError(f"Missing NBT long {name!r}")
    return struct.unpack_from(">q", data, offset + len(marker))[0]


def verify(sd, previous, player=False):
    config = sd.read("pumpkin/pumpkin.toml")
    log = sd.read("pumpkin/console.log")
    sessions = log.split(b"Pumpkin / Nintendo Wii")
    latest = sessions[-1]
    expected = (b"All worlds loaded successfully.", b"Server is now running",
                b"Completed save!", b"The server has stopped.")
    if len(sessions) < 2 or not config or not all(line in latest for line in expected):
        raise ValueError("Missing configuration, startup or clean shutdown in the latest session")
    if any(error in latest for error in (b"panicked at", b"Aborted at", b"ERROR ",
                                         b"Failed to create backup", b"\0")):
        raise ValueError("Errors in the latest session. Inspect pumpkin/console.log")

    level = sd.read("pumpkin/world/level.dat")
    backup = sd.read("pumpkin/world/level.dat_old")
    settings = sd.read("pumpkin/world/data/minecraft/world_gen_settings.dat")
    clocks = sd.read("pumpkin/world/data/minecraft/world_clocks.dat")
    for data in (level, backup, settings, clocks):
        if not gzip.decompress(data).startswith(b"\x0a\x00\x00"):
            raise ValueError("Invalid gzip NBT root tag")
    report = {
        "sessions": len(sessions) - 1,
        "seed": nbt_long(gzip.decompress(settings), b"seed"),
        "ticks": nbt_long(gzip.decompress(clocks), b"total_ticks"),
        "level_sha256": hashlib.sha256(level).hexdigest(),
        "backup_sha256": hashlib.sha256(backup).hexdigest(),
    }
    if previous:
        if (report["sessions"] != previous["sessions"] + 1 or b"No level.dat" in latest
                or report["seed"] != previous["seed"]):
            raise ValueError("The next session did not reload the same world")
        if report["backup_sha256"] != previous["level_sha256"]:
            raise ValueError("Backup does not match the previous save")
        if report["ticks"] <= previous["ticks"]:
            raise ValueError("The saved Overworld clock did not advance")
    if player:
        if b"WiiTest joined the game" not in latest:
            raise ValueError("The bot did not join in the last session")
        # Match the deterministic UUID assigned to the offline test player.
        digest = hashlib.md5(b"OfflinePlayer:WiiTest", usedforsecurity=False).digest()
        player_id = uuid.UUID(bytes=digest, version=3)
        player_data = gzip.decompress(sd.read(f"pumpkin/world/players/data/{player_id}.dat"))
        # Named TAG_List of exactly three TAG_Double values.
        pos = b"\x09\x00\x03Pos\x06\x00\x00\x00\x03"
        if not player_data.startswith(b"\x0a\x00\x00") or pos not in player_data:
            raise ValueError("Invalid saved player data")
        position = struct.unpack_from(">3d", player_data, player_data.index(pos) + len(pos))
        if not all(math.isfinite(value) for value in position):
            raise ValueError("Invalid saved player position")
        if previous and "position" in previous:
            if not math.isclose(position[0], previous["position"][0] + 1, abs_tol=0.01):
                raise ValueError("The returning player did not advance from the last saved position")
        folder = "pumpkin/world/dimensions/minecraft/overworld/region"
        cluster, _, _ = sd.lookup(folder)
        regions = [name for name, _, size, is_dir in sd.directory(cluster)
                   if not is_dir and size and name.lower().endswith(".pump")]
        if not regions or not sd.read(f"{folder}/{regions[0]}").startswith(b"PUMP"):
            raise ValueError("No Pumpkin terrain region on the SD card")
        report.update(player=str(player_id), position=position, regions=len(regions))
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path)
    parser.add_argument("--path", default="pumpkin/console.log")
    parser.add_argument("--verify", action="store_true", help="Check startup, shutdown and world data")
    parser.add_argument("--report", type=Path, help="Write verification results to a JSON file")
    parser.add_argument("--previous", type=Path, help="Compare this boot with the previous JSON report")
    parser.add_argument("--player", action="store_true", help="Also check the bot save and Overworld regions")
    args = parser.parse_args()
    with args.image.open("rb") as f:
        sd = Fat32(f)
        if args.verify or args.report or args.previous or args.player:
            previous = json.loads(args.previous.read_text(encoding="utf-8")) if args.previous else None
            report = json.dumps(verify(sd, previous, args.player), indent=2)
            if args.report:
                args.report.write_text(report + "\n", encoding="utf-8")
            print(report)
            return
        cluster, size, directory = sd.lookup(args.path)
        if directory:
            for name, _, length, folder in sd.directory(cluster):
                print(f"{length:10} {name}{'/' if folder else ''}")
        else:
            sys.stdout.flush()
            sys.stdout.buffer.write(sd.read(args.path))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, EOFError, struct.error) as error:
        sys.exit(f"SD check failed: {error}")
