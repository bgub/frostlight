#!/usr/bin/python3
"""Stand-ins for ssh, systemctl and frostlight-session. Never forward a command."""
import json
import os
from pathlib import Path
import socket
import struct
import sys
import time

ROOT = Path(os.environ["HOME"])
BUNDLE = "org.example.Pattern"
OUT = sys.stdout.buffer
ARGS = sys.argv[1:]


def log(event, **fields):
    # One append per record, including during concurrent launches.
    line = json.dumps(dict(event=event, pid=os.getpid(), **fields)) + "\n"
    with (ROOT / "events").open("ab", buffering=0) as dst:
        dst.write(line.encode())


def flag(name):
    return (ROOT / name).exists()


def reply(op):
    title = (ROOT / "title").read_text()
    if op == "targets":
        return f"{BUNDLE}\t\t42\t7\tPattern\t{title}\n".encode()
    if op == "catalog":
        app = dict(name="Pattern", icon="", running=True)
        window = dict(id=42, pid=7, bundle=BUNDLE, title=title)
        return json.dumps(dict(apps={BUNDLE: app}, windows=[window])).encode()
    if op == "status":
        return b"capture=1 input=0 AX=0\n"
    if op == "ping":
        return b"PONG\n"
    raise ValueError(op)


def send(data):
    OUT.write(data)
    OUT.flush()


def resident(path):
    with socket.socket(socket.AF_UNIX) as master:
        master.bind(path)
        master.listen(64)
        serve()


def serve():
    if flag("old"):
        send(b"ERROR unknown command\n")
        return
    send(b"FROSTLIGHT-RESIDENT 1\n")
    for line in sys.stdin.buffer:
        op = line.decode("ascii").rstrip("\n")
        log("resident", op=op)
        if flag("stall"):
            log("stalled", op=op)
            time.sleep(60)  # silent peer with an apparently usable control socket
        if flag("oversize"):
            send(struct.pack(">I", 32 * 1024**2 + 1))
            time.sleep(60)
        if flag("truncated"):
            send(b"\0\0\0\x05PO")
            return
        data = reply(op)
        if op == "ping" and flag("bad-pong"):
            data = b"NOPE\n"
        if op == "catalog" and flag("error"):
            data = b"ERROR unavailable\n"
        send(struct.pack(">I", len(data)) + data)


def stream(request):
    # Even a control request receives a read-only greeting. No input is accepted.
    if request.startswith(("wire2 view mirror ", "wire2 control mirror ")):
        send(b"TARGET\t42\t7\tPattern\tSynthetic\n")
    elif not request.startswith(("wire2 view window 42 7 ", "wire2 control window 42 7 ")):
        raise ValueError(request)
    elif flag("partial"):
        (ROOT / "partial").unlink()
        send(b"FROST2 32")
        return
    elif flag("locked"):
        (ROOT / "locked").unlink()
        send(b"FAIL2 locked Synthetic lock\n")
        return
    private = int(request.endswith(" private"))
    send(f"FROST2 320 200 0 0 0 {private}\n".encode())
    frame = (ROOT / "frame.h264").read_bytes()
    if not 0 < len(frame) <= 16384:
        raise ValueError("expected one video chunk")
    send(struct.pack(">4sIQQQIII", b"VID2", len(frame), 1, 0, 1, len(frame), 0, 0) + frame)
    observe = flag("observe")
    for line in sys.stdin.buffer:
        if observe:
            if line.startswith(b"I "):
                log("input", opcode=line.split()[2].decode("ascii"))
            elif line == b"PING 2\n":
                send(b"END2" + bytes(40))
                return
        elif line.startswith(b"A 1 "):
            # Decoded, not yet presented. Keep END2 out of the pending frame.
            time.sleep(.15)
            if flag("drop") and " mirror " in request:
                return
            send(b"END2" + bytes(40))
            return


def ssh():
    path = ARGS[ARGS.index("-S") + 1] if "-S" in ARGS else None
    if "-O" in ARGS:
        log("control", args=ARGS, path=path)
        return 0 if path and Path(path).is_socket() else 1
    host, command = ARGS[ARGS.index("--") + 1:]
    request = command.split(" --bridge ", 1)[1]
    log("ssh", host=host, request=request, path=path, args=ARGS)
    if "-oControlMaster=yes" in ARGS:
        if request != "resident":
            raise ValueError(request)
        resident(path)
        return
    if path and path != "none":
        with socket.socket(socket.AF_UNIX) as check:
            check.settimeout(1)
            check.connect(path)
    if request.startswith("wire2 "):
        stream(request)
    elif request == "capabilities":
        send(b"OLD\n" if flag("no-private") else b"FROST2\n")
    else:
        send(reply(request))


def main():
    name = Path(sys.argv[0]).name
    if name == "ssh":
        return ssh()
    log(name, args=ARGS)
    if name == "systemctl":
        if "is-active" in ARGS:
            return 3
        return 0 if "start" in ARGS and flag("start-service") else 1
    if name == "launchctl":
        return 0 if "kickstart" in ARGS and flag("start-service") else 1
    if name == "frostlight-session":
        if ARGS == ["ensure", "--mirror"]:
            if flag("hold-helper"):
                time.sleep(60)
            time.sleep(.4)  # overlap the two clients
            print("CHECK_CONSOLE")
            return 0
        if ARGS == ["status"]:
            print("Mac locked. Frostlight session inactive")
            return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())
