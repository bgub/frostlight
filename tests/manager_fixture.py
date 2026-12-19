"""Private Linux environment shared by the manager tests and connection benchmark."""
import base64
from contextlib import contextmanager
import json
import os
from pathlib import Path
import select
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time

ID = "0123456789abcdef"
HOST = "studio"
BUNDLE = "org.example.Pattern"
BINARY = Path(
    os.environ.get(
        "FROSTLIGHT_TEST_BIN",
        str(Path(__file__).resolve().parents[1] / "target/release/frostlight"),
    )
)


def until(check, timeout=5, interval=.04):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        result = check()
        if result:
            return result
        time.sleep(interval)
    raise AssertionError(f"timed out waiting for {check.__name__}")


def frame():
    # One synthetic blue 320x200 Annex B IDR, libx264 High, no SEI.
    # No command-line encoder or ffmpeg executable required.
    return base64.b64decode(
        "AAAAAWdkAA2ssgKDfy4CIAAAAwAgAAAGUeKFSQAAAAFo68PLIsAAAAFliIQEv/7oyfzLLEeT0++0lfe1pxzCPR0w6vUc"
        "o+Q2jEXlEQwABgIooSPDbIiL1TsDkAAAImD/ji2UyWbxYf0="
    )


def kill_group(proc):
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.wait(timeout=3)


class Lab:
    def __init__(self, binary=BINARY, host=HOST):
        self.temp = tempfile.TemporaryDirectory(
            prefix="fl.", dir="/private/tmp" if sys.platform == "darwin" else None
        )
        self.root = root = Path(self.temp.name).resolve()
        self.host = host
        self.manager = None
        self.config = root / "config/frostlight"
        self.config.mkdir(parents=True)
        self.runtime = root / "r"
        self.runtime.mkdir(mode=0o700)
        self.sock = self.runtime / "frostlight/manager.sock"
        self.bin = root / ".local/lib/frostlight"
        self.bin.mkdir(parents=True)
        # current_exe() must resolve beside the fake Apple helper.
        self.exe = self.bin / "frostlight"
        shutil.copy2(binary, self.exe)
        for name in ("ssh", "systemctl", "launchctl", "frostlight-session"):
            (self.bin / name).symlink_to(Path(__file__).resolve().with_name("manager_fake.py"))
        if Path("/usr/bin/timeout").exists():
            (self.bin / "timeout").symlink_to("/usr/bin/timeout")
        video_driver = "dummy" if sys.platform == "darwin" else "offscreen"
        self.env = dict(
            HOME=str(root), TMPDIR=str(root), PATH=str(self.bin),
            XDG_CONFIG_HOME=str(root / "config"), XDG_DATA_HOME=str(root / "data"),
            XDG_RUNTIME_DIR=str(self.runtime), XDG_CACHE_HOME=str(root / "cache"),
            XDG_STATE_HOME=str(root / "state"), DBUS_SESSION_BUS_ADDRESS=f"unix:path={root}/no-bus",
            SDL_VIDEO_DRIVER=video_driver, SDL_AUDIO_DRIVER="dummy",
            SDL_RENDER_DRIVER="software", FROSTLIGHT_DECODER="software",
        )
        (root / "title").write_text("Synthetic")
        (root / "frame.h264").write_bytes(frame())
        (root / "events").touch()
        self.configure(host)

    @contextmanager
    def graphical_process(self, command, **env):
        binary = shutil.which(command[0])
        if not binary:
            raise AssertionError(f"Missing {command[0]} for graphical fixture")
        # Use the private home, runtime and bus. Never inherit a real display.
        with subprocess.Popen([binary, *command[1:]], cwd=self.root, env=self.env | env,
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              start_new_session=True) as child:
            try:
                yield child
            finally:
                child.terminate()
                try:
                    child.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    kill_group(child)

    @contextmanager
    def wayland(self, compositor):
        env = {}
        if compositor == "sway":
            config = self.root / "sway.conf"
            config.write_text("xwayland disable\nswaybg_command -\noutput * mode 1280x800\n")
            command = ["sway", "-c", str(config)]
            env.update(PATH="/usr/bin", WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="1",
                       WLR_RENDERER="pixman", WLR_LIBINPUT_NO_DEVICES="1")
        else:
            command = ["weston", "-B", "headless", "--renderer=pixman", "--shell=kiosk-shell.so",
                       "--no-config", "--idle-time=0", "--socket=wayland-synthetic"]
        with self.graphical_process(command, **env) as child:
            def ready():
                if child.poll() is not None:
                    raise AssertionError(f"{compositor} exited during startup")
                return next((p.name for p in self.runtime.glob("wayland-*") if p.is_socket()), None)

            self.env.pop("SDL_VIDEO_DRIVER")
            self.env.update(WAYLAND_DISPLAY=until(ready), XDG_SESSION_TYPE="wayland",
                            SDL_VIDEO_WAYLAND_ALLOW_LIBDECOR="0", LIBGL_ALWAYS_SOFTWARE="1")
            yield

    @contextmanager
    def xwayland(self):
        # A short-lived local X server inside our Weston, with an independent
        # MIT-MAGIC-COOKIE-1 record (wildcard family, automatic display number).
        auth = self.root / "xauthority"
        auth.write_bytes(b"\xff\xff\0\0\0\0\0\x12MIT-MAGIC-COOKIE-1\0\x10" + os.urandom(16))
        command = ["Xwayland", "-displayfd", "1", "-auth", str(auth),
                   "-nolisten", "tcp", "-shm", "-noreset"]
        with self.graphical_process(command, PATH="/usr/bin") as child:
            if not select.select([child.stdout], [], [], 5)[0]:
                raise AssertionError("Xwayland startup timed out")
            number = int(child.stdout.readline())
            self.env.update(DISPLAY=f":{number}", XAUTHORITY=str(auth))
            yield

    def configure(self, host, *, view_only=True):
        settings = dict(view_only=view_only, muted=True, clipboard=False, resize=False)
        machine = dict(id=ID, host=host, settings=settings)
        tmp = self.config / "new"
        tmp.write_text(json.dumps(dict(default=ID, machines=[machine])))
        tmp.replace(self.config / "machines.json")
        self.host = host

    def events(self, event, **filters):
        rows = map(json.loads, (self.root / "events").read_text().splitlines())
        return [row for row in rows if row["event"] == event and filters.items() <= row.items()]

    def cli(self, *args, check=True, timeout=8):
        result = subprocess.run([self.exe, *args], env=self.env, cwd=self.root, text=True,
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=timeout)
        if check and result.returncode:
            raise AssertionError(f"{args} failed: {result.stderr}")
        return result

    def status(self):
        data = json.loads(self.cli("manager", "status", "--json").stdout)
        machine, = data["machines"]
        if machine["id"] != ID or machine["host"] != self.host:
            raise AssertionError(machine)
        return machine

    def wait_state(self, state, timeout=5):
        def ready():
            if self.manager.poll() is not None:
                raise AssertionError((self.root / "log").read_text())
            return self.sock.is_socket() and self.status()["state"] == state

        try:
            until(ready, timeout)
        except AssertionError as e:
            raise AssertionError(f"expected {state}: {(self.root / 'log').read_text()} "
                                 f"{(self.root / 'events').read_text()}") from e

    def serve(self, state="connected"):
        with (self.root / "log").open("wb") as log:
            self.manager = subprocess.Popen(
                [self.exe, "manager", "serve"], env=self.env, cwd=self.root,
                stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
        until(self.sock.is_socket, interval=.005)
        if state:
            self.cli("manager", "reconnect")
            self.wait_state(state)

    def rpc(self, op, host=None):
        request = dict(op=op, id=ID, host=host or self.host)
        with socket.socket(socket.AF_UNIX) as conn:
            conn.settimeout(6)
            conn.connect(str(self.sock))
            conn.sendall(json.dumps(request).encode() + b"\n")
            with conn.makefile("rb") as reply:
                head = reply.read(5)
                if not head:
                    return None, b""
                n = int.from_bytes(head[1:], "big")
                if len(head) != 5 or n > 32 * 1024**2:
                    raise AssertionError(head)
                data = reply.read(n)
                if len(data) != n:
                    raise AssertionError("short reply")
                return head[:1], data

    def launch(self, *flags, expect_error=False):
        # Timestamp the real viewer's presentation message, excluding END2 and teardown.
        start = time.monotonic()
        proc = subprocess.Popen(
            [self.exe, "remote", BUNDLE, *flags], env=self.env, cwd=self.root,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
            start_new_session=True)
        first = None
        log = b""
        try:
            with proc.stderr:
                while True:
                    remaining = max(0, start + 10 - time.monotonic())
                    if not select.select([proc.stderr], [], [], remaining)[0]:
                        raise AssertionError(f"viewer hung: {log!r}")
                    data = os.read(proc.stderr.fileno(), 8192)
                    if not data:
                        break
                    log += data
                    if first is None and b"First frame presented" in log:
                        first = (time.monotonic() - start) * 1000
                proc.wait(timeout=2)
        finally:
            if proc.poll() is None:
                kill_group(proc)
        if expect_error and proc.returncode:
            return log
        expected_driver = b"via dummy /" if sys.platform == "darwin" else b"via offscreen /"
        if expect_error or proc.returncode or first is None or expected_driver not in log:
            raise AssertionError(log)
        return first

    def stop(self):
        self.cli("manager", "stop")
        code = self.manager.wait(timeout=6)
        if code:
            raise AssertionError(f"manager exit {code}")
        self.manager = None

    def close(self):
        try:
            if self.manager is not None:
                try:
                    self.stop()
                finally:
                    if self.manager is not None:
                        kill_group(self.manager)
        finally:
            self.temp.cleanup()
