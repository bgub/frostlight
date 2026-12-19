#!/usr/bin/env python3
"""Run with python3 -B tests/manager.py after a Linux release build."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time
import unittest

from manager_fixture import BUNDLE, ID, Lab, until


def pid_alive(pid):
    if sys.platform.startswith("linux"):
        return Path(f"/proc/{pid}").exists()
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True

PROFILE = os.environ.get(
    "FROSTLIGHT_TEST_PROFILE",
    "full" if (Path(__file__).resolve().parents[1] / "apple-session/Cargo.toml").is_file() else "core",
)
if PROFILE not in ("full", "core"):
    raise ValueError("Expected FROSTLIGHT_TEST_PROFILE=core or full")


class Connections(unittest.TestCase):
    def setUp(self):
        self.lab = Lab()
        self.addCleanup(self.lab.close)

    def masters(self):
        return self.lab.events("ssh", request="resident")

    def streams(self):
        return [e for e in self.lab.events("ssh") if e["request"].startswith("wire2 ")]

    def test_build_profile_without_session(self):
        result = subprocess.run([self.lab.exe, "--build-profile"], env={}, capture_output=True,
                                check=True, timeout=3)
        self.assertEqual(result.stdout, (PROFILE + "\n").encode())
        self.assertFalse(result.stderr)
        self.assertFalse(self.lab.events("ssh"))

    def test_decoder_probe_without_session(self):
        result = subprocess.run([self.lab.exe, "--test"], env={}, capture_output=True,
                                check=True, timeout=5)
        self.assertIn(b"Logical key mapping OK", result.stdout)
        self.assertFalse(self.lab.events("ssh"))

    def test_existing_runtime_and_single_owner(self):
        lab = self.lab
        directory = lab.sock.parent
        directory.mkdir()
        directory.chmod(0o755)  # the previous viewer's metrics directory
        lab.serve(state=None)
        self.assertEqual(directory.stat().st_mode & 0o777, 0o700)
        self.assertNotEqual(lab.cli("manager", "serve", check=False, timeout=2).returncode, 0)
        self.assertEqual(lab.status()["state"], "idle")
        self.assertFalse(self.masters())
        for op in ("preview 42 7", "wire2 view mirror org.example.Pattern 20", "unknown"):
            self.assertEqual(lab.rpc(op), (b"-", b""))
        self.assertFalse(lab.events("ssh"))
        lab.stop()
        directory.chmod(0o777)
        self.assertNotEqual(lab.cli("manager", "serve", check=False, timeout=2).returncode, 0)
        self.assertFalse(lab.sock.exists())

    def test_lifecycle_and_retry(self):
        lab = self.lab
        lab.serve()
        self.assertEqual(lab.status()["apple"], "disabled")
        master, = self.masters()
        self.assertTrue(Path(master["path"]).is_relative_to(lab.runtime))
        self.assertTrue(Path(master["path"]).is_socket())
        self.assertEqual(lab.sock.parent.stat().st_mode & 0o077, 0)
        self.assertIn("-oControlMaster=yes", master["args"])
        (lab.root / "drop").touch()
        lab.launch()
        first, retry = self.streams()
        self.assertEqual(first["path"], master["path"])
        self.assertEqual(first["request"], f"wire2 view mirror {BUNDLE} 20")
        self.assertEqual(retry["path"], "none")
        self.assertEqual(retry["request"], "wire2 view window 42 7 20")
        for call in lab.events("ssh"):
            for option in ("BatchMode=yes", "StrictHostKeyChecking=yes",
                           "ForwardAgent=no", "ClearAllForwardings=yes"):
                self.assertIn("-o" + option, call["args"])
        lab.stop()
        self.assertFalse(lab.sock.exists())
        for event in lab.events("ssh"):
            self.assertFalse(pid_alive(event["pid"]), event)
        for event in self.masters():
            self.assertFalse(Path(event["path"]).exists())

    def test_metadata(self):
        lab = self.lab
        lab.serve()
        with ThreadPoolExecutor(max_workers=4) as pool:
            rows = list(pool.map(lab.rpc, ["catalog"] * 4))
        self.assertEqual(len(set(rows)), 1)
        kind, payload = rows[0]
        self.assertEqual(kind, b"+")
        self.assertEqual(json.loads(payload)["windows"][0]["title"], "Synthetic")
        self.assertEqual(len(lab.events("resident", op="catalog")), 1)
        self.assertEqual(lab.rpc("status"), (b"+", b"capture=1 input=0 AX=0\n"))
        self.assertEqual(lab.cli("list").stdout, "42\tPattern\tSynthetic\n")
        self.assertTrue(lab.events("resident", op="targets"))
        (lab.root / "title").write_text("Changed")
        self.assertEqual(lab.rpc("catalog"), rows[0])
        time.sleep(1.1)
        self.assertIn("Changed", lab.cli("list").stdout)
        self.assertIn(b"Changed", lab.rpc("catalog")[1])
        self.assertFalse(lab.events("ssh", request="targets"))
        # A saved ID alone must not let a stale client talk to a renamed host.
        self.assertIn(lab.rpc("catalog", host="different")[0], (None, b"-", b"!"))
        self.assertNotIn("Changed", lab.cli("manager", "status", "--json").stdout)

    def test_reconnect_discards_cache(self):
        lab = self.lab
        lab.serve()
        self.assertIn(b"Synthetic", lab.rpc("catalog")[1])
        (lab.root / "title").write_text("Reconnected")
        lab.cli("manager", "reconnect", "--machine", ID)
        until(lambda: len(self.masters()) == 2)
        lab.wait_state("connected")
        self.assertIn(b"Reconnected", lab.rpc("catalog")[1])

    def test_reconnect_interrupts_stalled_catalog(self):
        lab = self.lab
        lab.serve()
        old, = self.masters()
        stall = lab.root / "stall"
        stall.touch()
        with ThreadPoolExecutor(max_workers=1) as pool:
            query = pool.submit(lab.rpc, "catalog")
            until(lambda: lab.events("stalled", op="catalog"))
            stall.unlink()
            lab.cli("manager", "reconnect", "--machine", ID)
            self.assertEqual(query.result(timeout=3), (None, b""))
        until(lambda: len(self.masters()) == 2)
        lab.wait_state("connected")
        self.assertFalse(Path(old["path"]).exists())
        self.assertIn(b"Synthetic", lab.rpc("catalog")[1])

    def test_interrupted_retry_then_lock_keeps_window(self):
        lab = self.lab
        self.apple()
        for name in ("drop", "partial", "locked"):
            (lab.root / name).touch()
        lab.launch()
        initial, *retries = self.streams()
        self.assertIn(" mirror ", initial["request"])
        self.assertEqual(len(retries), 3)
        for retry in retries:
            self.assertEqual(retry["request"], "wire2 control window 42 7 20")
            self.assertEqual(retry["path"], "none")
            self.assertNotIn("--mirror-ready", retry["args"][-1])
        self.assertEqual(len(self.helpers()), int(PROFILE == "full"))

    def test_per_machine_routing(self):
        lab = self.lab
        config = lab.config / "machines.json"
        saved = json.loads(config.read_text())
        other = "fedcba9876543210"
        saved["machines"].append(dict(id=other, host="laptop"))
        config.write_text(json.dumps(saved))
        lab.serve(state=None)
        self.assertIn("Synthetic", lab.cli("list").stdout)
        first, = self.masters()
        self.assertEqual(first["host"], lab.host)
        self.assertIn("Synthetic", lab.cli("list", "--machine", f"id:{other}").stdout)
        _, second = self.masters()
        self.assertEqual(second["host"], "laptop")
        self.assertNotEqual(first["path"], second["path"])
        lab.cli("manager", "reconnect", "--machine", other)
        until(lambda: len(self.masters()) == 3)
        self.assertEqual(self.masters()[-1]["host"], "laptop")
        self.assertTrue(Path(first["path"]).is_socket())
        lab.configure("renamed")
        self.assertIn("Synthetic", lab.cli("list").stdout)
        self.assertEqual(self.masters()[-1]["host"], "renamed")
        self.assertFalse(Path(first["path"]).exists())
        self.assertFalse(Path(second["path"]).exists())

    def test_heartbeat_replaces_stalled_master(self):
        lab = self.lab
        lab.serve()
        old, = self.masters()
        stall = lab.root / "stall"
        stall.touch()
        until(lambda: lab.events("stalled", op="ping"), 15)
        # Release only future requests. The old peer is still wedged.
        stall.unlink()
        self.assertLess(lab.launch(), 2500)
        self.assertEqual(self.streams()[0]["path"], "none")
        until(lambda: len(self.masters()) >= 2, 10)
        lab.wait_state("connected")
        self.assertFalse(pid_alive(old["pid"]))
        self.assertIn("Synthetic", lab.cli("list").stdout)

    def test_bad_heartbeat(self):
        lab = self.lab
        (lab.root / "bad-pong").touch()
        lab.serve(state="offline")
        until(lambda: lab.events("resident", op="ping"))
        lab.wait_state("offline")
        (lab.root / "bad-pong").unlink()
        lab.wait_state("connected", 10)
        self.assertGreaterEqual(len(self.masters()), 2)

    def test_replaced_control_socket(self):
        lab = self.lab
        lab.serve()
        old, = self.masters()
        path = Path(old["path"])
        with socket.socket(socket.AF_UNIX) as replacement:
            temp = lab.root / "replacement"
            replacement.bind(str(temp))
            replacement.listen()
            temp.replace(path)
            lab.launch()
            self.assertNotEqual(self.streams()[0]["path"], old["path"])
            until(lambda: len(self.masters()) >= 2)
            lab.wait_state("connected")
            self.assertNotEqual(self.masters()[-1]["path"], old["path"])

    def test_malformed_metadata(self):
        lab = self.lab
        lab.serve()
        for name in ("oversize", "truncated"):
            with self.subTest(fault=name):
                fault = lab.root / name
                fault.touch()
                count = len(self.masters())
                self.assertIn("Synthetic", lab.cli("list").stdout)
                self.assertEqual(len(lab.events("ssh", request="targets")), count)
                fault.unlink()
                until(lambda: len(self.masters()) > count, 10)
                lab.wait_state("connected")
                self.assertEqual(lab.rpc("status")[0], b"+")
        (lab.root / "error").touch()
        self.assertEqual(lab.rpc("catalog"), (b"+", b"ERROR unavailable\n"))
        (lab.root / "error").unlink()
        self.assertIn(b"Synthetic", lab.rpc("catalog")[1])

    def test_old_host(self):
        lab = self.lab
        (lab.root / "old").touch()
        lab.serve(state="idle")
        self.assertIn("Synthetic", lab.cli("list").stdout)
        lab.launch()
        self.assertTrue(lab.events("ssh", request="targets"))
        self.assertEqual(self.streams()[0]["path"], "none")
        time.sleep(1.2)
        self.assertEqual(len(self.masters()), 1)
        (lab.root / "old").unlink()
        lab.cli("manager", "reconnect")
        lab.wait_state("connected")

    def test_no_service(self):
        lab = self.lab
        lab.cli("manager", "status", "--json", check=False)
        lab.cli("manager", "stop", check=False)
        self.assertFalse(lab.events("systemctl"))
        self.assertFalse(lab.events("launchctl"))
        self.assertFalse(lab.events("ssh"))
        self.assertIn("Synthetic", lab.cli("list").stdout)
        if sys.platform.startswith("linux"):
            self.assertIn(["--user", "start", "--no-block", "frostlight-manager.service"],
                          [row["args"] for row in lab.events("systemctl")])
        else:
            # Without an opt-in LaunchAgent plist, macOS never spawns a manager.
            self.assertFalse(lab.events("launchctl"))
        lab.launch()
        self.assertFalse(lab.sock.exists())
        self.assertEqual(self.streams()[0]["path"], "none")

    def test_missing_optional_services_and_renderer(self):
        lab = self.lab
        for helper in ("systemctl", "launchctl", "frostlight-session"):
            (lab.bin / helper).unlink()
        lab.env.update(SDL_AUDIO_DRIVER="missing", SDL_RENDER_DRIVER="missing",
                       XDG_CURRENT_DESKTOP="GNOME")
        expected_driver = "via dummy / software" if sys.platform == "darwin" else "via offscreen / software"
        for runtime in (True, False):
            if not runtime:
                del lab.env["XDG_RUNTIME_DIR"]
                if sys.platform == "darwin":
                    # Stay strictly isolated inside lab.root (never touch the real user's runtime dir).
                    del lab.env["TMPDIR"]
            result = lab.cli("remote", BUNDLE)
            self.assertIn(expected_driver, result.stderr)
            self.assertIn("Audio unavailable", result.stderr)
            self.assertIn("First frame presented", result.stderr)
            self.assertIn("Synthetic", lab.cli("list").stdout)
        self.assertEqual([e["path"] for e in self.streams()], ["none", "none"])
        self.assertFalse(lab.sock.exists())

    def test_host_declines_control(self):
        lab = self.lab
        config = lab.config / "machines.json"
        data = json.loads(config.read_text())
        data["machines"][0]["settings"].update(view_only=False, resize=True, clipboard=True,
                                               muted=False, capture_shortcuts=True)
        config.write_text(json.dumps(data))
        lab.env["SDL_AUDIO_DRIVER"] = "missing"
        (lab.root / "observe").touch()
        result = lab.cli("remote", BUNDLE)
        self.assertIn(" control mirror ", self.streams()[0]["request"])
        self.assertIn("First frame presented", result.stderr)
        # No resize, clipboard subscription or input after a read-only greeting.
        self.assertEqual([event["opcode"] for event in lab.events("input")], ["U"])

    def check_wayland(self, compositor):
        lab = self.lab
        with lab.wayland(compositor):
            (lab.root / "drop").touch()
            result = lab.cli("remote", BUNDLE)
            self.assertIn("via wayland / software", result.stderr)
            self.assertEqual(result.stderr.count("First frame presented"), 2)
            initial, retry = self.streams()
            self.assertIn(" mirror ", initial["request"])
            self.assertEqual(retry["request"], "wire2 view window 42 7 20")

    @unittest.skipUnless(os.environ.get("FROSTLIGHT_TEST_WESTON") == "1", "requires Weston")
    def test_headless_wayland(self):
        self.check_wayland("weston")

    @unittest.skipUnless(os.environ.get("FROSTLIGHT_TEST_SWAY") == "1", "requires Sway")
    def test_headless_sway(self):
        self.check_wayland("sway")

    @unittest.skipUnless(os.environ.get("FROSTLIGHT_TEST_XWAYLAND") == "1", "requires Weston and Xwayland")
    def test_mixed_display_and_overrides(self):
        lab = self.lab
        with lab.wayland("weston"), lab.xwayland():
            # A successful explicit X11 connection proves both backends were available.
            for override, expected in [(None, "wayland"), ("x11", "x11"), ("offscreen", "offscreen")]:
                with self.subTest(driver=override):
                    if override:
                        lab.env["SDL_VIDEO_DRIVER"] = override
                    result = lab.cli("remote", BUNDLE)
                    self.assertIn(f"via {expected} / software", result.stderr)
                    self.assertIn("First frame presented", result.stderr)

    def test_lazy_start(self):
        lab = self.lab
        (lab.root / "start-service").touch()
        if sys.platform == "darwin":
            plist = lab.root / "Library/LaunchAgents/com.bgub.frostlight.manager.plist"
            plist.parent.mkdir(parents=True, exist_ok=True)
            plist.write_text("<plist/>")
            with ThreadPoolExecutor(max_workers=1) as pool:
                launch = pool.submit(lab.cli, "list")
                until(lambda: lab.events("launchctl"))
                lab.serve(state=None)
                self.assertIn("Synthetic", launch.result().stdout)
            self.assertIn("Synthetic", lab.cli("list").stdout)
            self.assertTrue(lab.events("resident", op="targets"))
            self.assertEqual(len(lab.events("launchctl")), 1)
            return
        # Simulate systemd accepting the request, keeping the child under test supervision.
        with ThreadPoolExecutor(max_workers=1) as pool:
            launch = pool.submit(lab.cli, "list")
            until(lambda: lab.events("systemctl"))
            lab.serve(state=None)
            self.assertIn("Synthetic", launch.result().stdout)
        self.assertIn("Synthetic", lab.cli("list").stdout)
        self.assertTrue(lab.events("resident", op="targets"))
        self.assertEqual(len(lab.events("systemctl")), 1)

    def test_malformed_local_reply(self):
        lab = self.lab
        lab.sock.parent.mkdir(mode=0o700)
        with socket.socket(socket.AF_UNIX) as bad, ThreadPoolExecutor(max_workers=1) as pool:
            bad.bind(str(lab.sock))
            bad.listen()
            bad.settimeout(3)
            for header in (b"+\xff\xff\xff\xff", b"?\0\0\0\0", b"+\0\0\0\x10short"):
                query = pool.submit(lab.cli, "list")
                with bad.accept()[0] as conn:
                    conn.settimeout(2)
                    with conn.makefile("rb") as request:
                        self.assertEqual(json.loads(request.readline(1024))["op"], "targets")
                    conn.sendall(header)
                self.assertIn("Synthetic", query.result().stdout)
        self.assertEqual(len(lab.events("ssh", request="targets")), 3)

    def test_disabled(self):
        lab = self.lab
        lab.serve()
        lab.env["FROSTLIGHT_MANAGER"] = "0"
        self.assertIn("Synthetic", lab.cli("list").stdout)
        lab.launch()
        self.assertTrue(lab.events("ssh", request="targets"))
        self.assertEqual(self.streams()[0]["path"], "none")
        self.assertFalse(lab.events("resident", op="targets"))

    def apple(self):
        self.lab.configure("mac-mini", view_only=False)
        (self.lab.config / "apple-session-mac-mini").touch()
        self.lab.serve()
        self.assertFalse(self.helpers())
        expected = "inactive" if PROFILE == "full" else "unsupported"
        self.assertEqual(self.lab.status()["apple"], expected)

    def helpers(self):
        return [e for e in self.lab.events("frostlight-session") if e["args"][0] == "ensure"]

    def test_view_only_never_requests_sign_in(self):
        lab = self.lab
        lab.configure("mac-mini", view_only=False)
        (lab.config / "apple-session-mac-mini").touch()
        lab.serve()
        lab.cli("window", "42", "--owner", "7", "--view-only")
        lab.configure("mac-mini")
        lab.launch()
        for op in ("mirror", "ensure"):
            self.assertEqual(lab.rpc(op), (b"-", b""))
        self.assertFalse(self.helpers())
        self.assertTrue(all("wire2 view " in e["request"] for e in self.streams()))

    @unittest.skipUnless(PROFILE == "core", "core build only")
    def test_stale_opt_in_and_helper_are_inert(self):
        self.apple()
        lab = self.lab
        for op in ("mirror", "ensure"):
            self.assertEqual(lab.rpc(op), (b"-", b""))
        lab.launch()
        lab.stop()
        lab.env["FROSTLIGHT_MANAGER"] = "0"
        lab.launch()
        self.assertFalse(lab.events("frostlight-session"))
        self.assertFalse(lab.events("systemctl"))
        for stream in self.streams():
            self.assertNotIn("--mirror-ready", stream["args"][-1])

    @unittest.skipUnless(PROFILE == "full", "requires optional Apple integration")
    def test_concurrent_launch(self):
        self.apple()
        with ThreadPoolExecutor(max_workers=2) as pool:
            list(pool.map(lambda _: self.lab.launch(), range(2)))
        helper, = self.helpers()
        self.assertEqual(helper["args"], ["ensure", "--mirror"])
        master, = self.masters()
        streams = self.streams()
        self.assertEqual(len({e["pid"] for e in streams}), 2)
        for stream in streams:
            self.assertEqual(stream["path"], master["path"])
            self.assertIn("--mirror-ready", stream["args"][-1])

    @unittest.skipUnless(PROFILE == "full", "requires optional Apple integration")
    def test_stop_during_sign_in(self):
        self.apple()
        lab = self.lab
        (lab.root / "hold-helper").touch()
        with ThreadPoolExecutor(max_workers=1) as pool:
            launch = pool.submit(lab.launch, expect_error=True)
            helper, = until(self.helpers)
            lab.stop()
            self.assertIn(b"Error", launch.result())
        self.assertFalse(pid_alive(helper["pid"]))
        self.assertEqual(len(self.helpers()), 1)
        self.assertFalse(self.streams())

    def test_private(self):
        lab = self.lab
        self.apple()
        (lab.root / "no-private").touch()
        self.assertIn(b"private", lab.launch("--private", expect_error=True))
        self.assertFalse(self.streams())
        (lab.root / "no-private").unlink()
        (lab.root / "drop").touch()
        self.assertIn(b"First frame presented", lab.launch("--private", expect_error=True))
        stream, = self.streams()
        self.assertTrue(stream["request"].endswith(" private"))
        self.assertEqual(stream["path"], "none")
        self.assertIn("Synthetic", lab.cli("list", "--private").stdout)
        self.assertFalse(lab.events("resident", op="targets"))
        self.assertEqual([row["path"] for row in lab.events("ssh", request="capabilities")],
                         ["none", "none"])
        self.assertFalse(self.helpers())
        self.assertFalse((lab.root / "cache/frostlight/windows").exists())
        self.assertFalse((lab.root / "data/applications").exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
