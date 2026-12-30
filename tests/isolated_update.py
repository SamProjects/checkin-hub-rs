"""Run against the built Linux binary in a disposable, network-disabled container.

From the repository root, after building the Linux binary:

docker run --rm --network none -v "$PWD:/fixtures:ro" python:3.12-slim \
    python /fixtures/tests/isolated_update.py /fixtures/target/debug/checkin-hub-rs
"""

import fcntl
import json
import os
import shutil
import subprocess
import sys
import time
import unittest
from contextlib import contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.error import URLError
from urllib.request import urlopen


ROOT = Path("/opt/checkin-hub-rs")
BIN = ROOT / "bin"
WORK = BIN / ".work"
PROGRAM = BIN / "checkin-hub-rs"
INBOX = ROOT / ".upgrade/inbox"
SERVICE = (12001, 12001)
OTHER = (12002, 12002)
SYSTEM = (0, 0)
DEFAULT_PORT = 5700
CUSTOM_PORT = 15700
OLD = b"#!/bin/sh\nexit 67\n"


def ids(identity):
    return ":".join(map(str, identity))


def put(path, payload, mode, identity):
    path.write_bytes(payload)
    path.chmod(mode)
    os.chown(path, *identity)


def directory(path, mode, identity):
    path.mkdir(mode=mode)
    path.chmod(mode)
    os.chown(path, *identity)


class IsolatedUpdateTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        fixture = TemporaryDirectory(prefix="checkin-update-")
        cls.addClassCleanup(fixture.cleanup)
        path = Path(fixture.name)
        path.chmod(0o755)
        cls.binary = path / "checkin-hub-rs"
        shutil.copyfile(APP_BINARY, cls.binary)
        cls.binary.chmod(0o755)

    def setUp(self):
        directory(ROOT, 0o755, (0, 0))
        self.addCleanup(shutil.rmtree, ROOT)
        directory(BIN, 0o755, SYSTEM)
        directory(WORK, 0o700, SYSTEM)
        directory(ROOT / ".upgrade", 0o755, (0, 0))
        directory(INBOX, 0o700, SERVICE)
        directory(ROOT / "data", 0o700, SERVICE)
        directory(ROOT / "plugins", 0o700, SERVICE)
        put(PROGRAM, OLD, 0o755, SYSTEM)
        put(BIN / "version", b"0.0.0\n", 0o644, SYSTEM)
        put(BIN / "status", b"idle\n", 0o644, SYSTEM)
        self.write_config()

    def write_config(self, port=None):
        content = '[global]\ndata_dir = "data"\nplugins_dir = "plugins"\n'
        if port is not None:
            content += f"port = {port}\n"
        put(ROOT / "config.toml", content.encode(), 0o640, (0, SERVICE[1]))

    def maintenance(self, action, *args, identity=SERVICE, **kwargs):
        return subprocess.run(
            [self.binary, "maintenance", action, ids(identity), *args],
            capture_output=True,
            text=True,
            timeout=40,
            **kwargs,
        )

    def switched(self, next_version):
        # Model the persisted state after the atomic rename, before service restart
        # and health verification. The old executable remains linked in the journal.
        # A legacy trigger owns the lock through restart and verification.
        trigger = (ROOT / ".update-trigger.lock").open("a")
        self.addCleanup(trigger.close)
        fcntl.flock(trigger, fcntl.LOCK_EX)
        os.link(PROGRAM, WORK / "backup")
        state = {"Switching": {"current": "0.0.0", "next": next_version}}
        put(WORK / "transaction", json.dumps(state).encode(), 0o600, SYSTEM)
        candidate = WORK / "program"
        put(candidate, APP_BINARY.read_bytes(), 0o755, SYSTEM)
        candidate.replace(PROGRAM)
        put(BIN / "status", b"running\n", 0o644, SYSTEM)

    def verify_rollback(self, action, *args):
        result = self.maintenance(action, *args)
        self.assertEqual(result.returncode, 43, result)
        self.assertEqual(PROGRAM.read_bytes(), OLD)
        self.assertEqual((BIN / "version").read_text().strip(), "0.0.0")
        self.assertEqual((BIN / "status").read_text().strip(), "rollback")
        self.assertFalse((WORK / "transaction").exists())
        self.assertFalse((WORK / "backup").exists())
        self.assertEqual(self.maintenance("apply").returncode, 0)

    def test_service_cannot_run_root_transaction(self):
        result = self.maintenance("apply", user=SERVICE[0], group=SERVICE[1], extra_groups=[])
        self.assertNotEqual(result.returncode, 0, result)
        self.assertIn("upgrade transactions require root:root", result.stderr)
        self.assertEqual((BIN / "status").read_text().strip(), "idle")

    def test_symlink_request_does_not_follow_target(self):
        target = ROOT / "data"
        request = INBOX / "request"
        request.symlink_to(target)
        result = self.maintenance("apply")
        self.assertEqual(result.returncode, 0, result)
        self.assertTrue(target.is_dir())
        self.assertTrue(request.is_symlink())
        self.assertFalse((WORK / "transaction").exists())

    def test_no_request_is_idle(self):
        result = self.maintenance("apply")
        self.assertEqual(result.returncode, 0, result)
        self.assertEqual(PROGRAM.read_bytes(), OLD)
        self.assertFalse((WORK / "transaction").exists())

    def test_reject_nonempty_request_and_preserve_contents(self):
        request = INBOX / "request"
        directory(request, 0o755, SERVICE)
        (request / "fixture").write_text("untouched")
        result = self.maintenance("apply")
        self.assertNotEqual(result.returncode, 0, result)
        self.assertEqual((BIN / "status").read_text().strip(), "failed")
        self.assertEqual(PROGRAM.read_bytes(), OLD)
        self.assertEqual((request / "fixture").read_text(), "untouched")
        self.assertFalse((WORK / "transaction").exists())

    def test_recovery_after_interrupted_switch(self):
        self.switched("1.2.3")
        self.verify_rollback("apply")

    def test_failed_health_rolls_back(self):
        self.switched("1.2.3")
        self.verify_rollback("verify", str(DEFAULT_PORT))

    def test_program_runs_only_as_service_uid(self):
        put(PROGRAM, b'#!/bin/sh\nid -u; id -g; grep "^NoNewPrivs:" /proc/self/status\n', 0o755, SYSTEM)
        rejected = self.maintenance("start", "127.0.0.1", identity=SYSTEM)
        self.assertNotEqual(rejected.returncode, 0, rejected)
        self.assertEqual(rejected.stdout, "")
        result = self.maintenance("start", "127.0.0.1")
        self.assertEqual(result.returncode, 0, result)
        uid, gid, no_new_privs = result.stdout.splitlines()
        self.assertEqual((uid, gid), tuple(map(str, SERVICE)))
        self.assertEqual(no_new_privs.split()[-1], "1")

    @contextmanager
    def running_daemon(self, port):
        endpoint = f"http://127.0.0.1:{port}/api/auth/status"
        expected = subprocess.check_output([APP_BINARY, "--version"], text=True).split()[-1]
        with subprocess.Popen(
            [APP_BINARY, "maintenance", "start", ids(SERVICE), "127.0.0.1"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        ) as app:
            try:
                for _ in range(60):
                    self.assertIsNone(app.poll(), "daemon exited before health check")
                    try:
                        with urlopen(endpoint, timeout=0.5) as response:
                            health = json.load(response)
                        self.assertEqual(health["version"], expected)
                        break
                    except URLError:
                        time.sleep(0.1)
                else:
                    self.fail(f"daemon failed to become healthy on port {port}")
                yield
            finally:
                app.terminate()
                app.wait(timeout=5)

    def verify_success(self, port):
        version = subprocess.check_output([APP_BINARY, "--version"], text=True).split()[-1]
        self.switched(version)
        resolved = self.maintenance("port")
        self.assertEqual(resolved.returncode, 0, resolved)
        self.assertEqual(resolved.stdout.strip(), str(port))
        with self.running_daemon(port):
            ready = self.maintenance("ready", version)
            self.assertEqual(ready.returncode, 0, ready)
            result = self.maintenance("verify", str(port))
            self.assertEqual(result.returncode, 0, result)
            self.assertEqual((BIN / "version").read_text().strip(), version)
            self.assertEqual((BIN / "status").read_text().strip(), "success")
            self.assertFalse((WORK / "transaction").exists())
            self.assertFalse((WORK / "backup").exists())

    def test_builtin_trigger_without_cron(self):
        shutil.copyfile(APP_BINARY, PROGRAM)
        with self.running_daemon(DEFAULT_PORT):
            if not (WORK / "supervisor").exists():
                self.skipTest("requires embedded public key")
            put(INBOX / "approved-version", b"0.0.0", 0o600, SERVICE)
            directory(INBOX / "request", 0o700, SERVICE)
            for _ in range(60):
                if (BIN / "status").read_text().strip() == "failed":
                    break
                time.sleep(0.1)
            self.assertFalse((INBOX / "request").exists())
            self.assertEqual((BIN / "status").read_text().strip(), "failed")
            self.assertFalse((WORK / "transaction").exists())

    def test_default_port_verify(self):
        self.verify_success(DEFAULT_PORT)

    def test_custom_port_verified_by_actual_daemon(self):
        self.write_config(CUSTOM_PORT)
        # 'port' uses the same read permissions as start and ready after dropping
        # privileges. In particular, another account cannot read config.toml.
        forbidden = self.maintenance("port", identity=OTHER)
        self.assertNotEqual(forbidden.returncode, 0, forbidden)
        self.assertEqual(forbidden.stdout, "")
        self.verify_success(CUSTOM_PORT)

    def test_custom_port_wrong_version_rolls_back(self):
        self.write_config(CUSTOM_PORT)
        self.switched("999.999.999")
        with self.running_daemon(CUSTOM_PORT):
            self.verify_rollback("verify", str(CUSTOM_PORT))


if __name__ == "__main__":
    if sys.platform != "linux" or os.geteuid() != 0 or not Path("/.dockerenv").is_file():
        raise SystemExit("Run this test as root in a disposable Linux container")
    if ROOT.exists() or ROOT.is_symlink():
        raise SystemExit(f"Test requires a fresh container with no {ROOT}")
    (binary,) = sys.argv[1:]
    APP_BINARY = Path(binary).resolve(strict=True)
    unittest.main(argv=sys.argv[:1])
