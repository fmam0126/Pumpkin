"""Check the Java status handshake and ping on Dolphin's local Wii server."""
import argparse
import json
import socket
import struct
import time


def varint(value):
    data = bytearray()
    while value >= 128:
        data.append((value & 127) | 128)
        value >>= 7
    data.append(value)
    return bytes(data)


def read_varint(stream):
    value = 0
    for shift in range(0, 35, 7):
        byte = stream.read(1)
        if not byte:
            raise EOFError("Connection closed before a complete response")
        value |= (byte[0] & 127) << shift
        if byte[0] < 128:
            return value
    raise ValueError("Invalid VarInt")


def ping(port, protocol, timeout):
    with socket.create_connection(("127.0.0.1", port), timeout=timeout) as sock:
        with sock.makefile("rb") as stream:
            handshake = (b"\x00" + varint(protocol) + b"\x09localhost" +
                         struct.pack(">H", port) + b"\x01")
            sock.sendall(varint(len(handshake)) + handshake + b"\x01\x00")
            length = read_varint(stream)
            if length > 1024 * 1024 or read_varint(stream) != 0:
                raise ValueError("Unexpected status response")
            size = read_varint(stream)
            if 1 + len(varint(size)) + size != length:
                raise ValueError("Invalid JSON length")
            response = json.loads(stream.read(size))
            if response["version"]["protocol"] != protocol:
                raise ValueError(f"Unexpected version: {response['version']}")
            nonce = time.monotonic_ns()
            packet = b"\x09\x01" + struct.pack(">q", nonce)
            sock.sendall(packet)
            if stream.read(len(packet)) != packet:
                raise ValueError("Incorrect pong")
            return response, (time.monotonic_ns() - nonce) / 1e6


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=25565)
    parser.add_argument("--protocol", type=int, default=778)
    parser.add_argument("--timeout", type=float, default=8)
    parser.add_argument("--wait-empty", action="store_true",
                        help="Wait for Pumpkin to finish removing the test player")
    args = parser.parse_args()
    deadline = time.monotonic() + args.timeout
    while True:
        response, elapsed = ping(args.port, args.protocol, args.timeout)
        if not args.wait_empty or response["players"]["online"] == 0:
            break
        if time.monotonic() >= deadline:
            raise SystemExit("Pumpkin still lists a player after disconnect")
        time.sleep(0.2)
    print(json.dumps(response, ensure_ascii=True))
    print(f"Verified Java status and pong in {elapsed:.1f} ms")
