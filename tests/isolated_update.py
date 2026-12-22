"""Run against built Linux binaries in a disposable, network-disabled container.

From the repository root, after building both Linux binaries:

docker run --rm --network none -v "$PWD:/fixtures:ro" python:3.12-slim \
    python /fixtures/tests/isolated_update.py /fixtures/target/debug/checkin-hub-rs \
    /fixtures/target/debug/checkin-updater
"""

import json
import os
import shutil
import subprocess
import sys
import time
import unittest
from contextlib import contextmanager
from pathlib import Path
from urllib.error import URLError
from urllib.request import urlopen


ROOT = Path("/opt/checkin-hub-rs")
BIN = ROOT / "bin"
WORK = BIN / ".work"
PROGRAM = BIN / "checkin-hub-rs"
INBOX = ROOT / ".upgrade/inbox"
SERVICE = (12001, 12001)
UPDATER = (12002, 12002)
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
    def setUp(self):
        directory(ROOT, 0o755, (0, 0))
        self.addCleanup(shutil.rmtree, ROOT)
        directory(BIN, 0o755, UPDATER)
        directory(WORK, 0o700, UPDATER)
        directory(ROOT / ".upgrade", 0o755, (0, 0))
        directory(INBOX, 0o770, (SERVICE[0], UPDATER[1]))
        directory(ROOT / "data", 0o700, SERVICE)
        directory(ROOT / "plugins", 0o700, SERVICE)
        put(PROGRAM, OLD, 0o755, UPDATER)
        put(BIN / "version", b"0.0.0\n", 0o644, UPDATER)
        put(BIN / "status", b"idle\n", 0o644, UPDATER)
        self.write_config()

    def write_config(self, port=None):
        content = '[global]\ndata_dir = "data"\nplugins_dir = "plugins"\n'
        if port is not None:
            content += f"port = {port}\n"
        put(ROOT / "config.toml", content.encode(), 0o640, (0, SERVICE[1]))

    def updater(self, action, identity=UPDATER, *args):
        return subprocess.run(
            [UPDATER_BINARY, action, ids(identity), *args],
            capture_output=True,
            text=True,
            timeout=30,
        )

    def switched(self, next_version):
        # Model the persisted state after the atomic rename, before service restart
        # and health verification. The old executable remains linked in the journal.
        os.link(PROGRAM, WORK / "backup")
        state = {"Switching": {"current": "0.0.0", "next": next_version}}
        put(WORK / "transaction", json.dumps(state).encode(), 0o600, UPDATER)
        candidate = WORK / "program"
        put(candidate, APP_BINARY.read_bytes(), 0o755, UPDATER)
        candidate.replace(PROGRAM)
        put(BIN / "status", b"running\n", 0o644, UPDATER)

    def verify_rollback(self, action, *args):
        result = self.updater(action, UPDATER, *args)
        self.assertEqual(result.returncode, 43, result)
        self.assertEqual(PROGRAM.read_bytes(), OLD)
        self.assertEqual((BIN / "version").read_text().strip(), "0.0.0")
        self.assertEqual((BIN / "status").read_text().strip(), "rollback")
        self.assertFalse((WORK / "transaction").exists())
        self.assertFalse((WORK / "backup").exists())
        self.assertEqual(self.updater("apply").returncode, 0)

    def test_no_request_is_idle(self):
        result = self.updater("apply")
        self.assertEqual(result.returncode, 0, result)
        self.assertEqual(PROGRAM.read_bytes(), OLD)
        self.assertFalse((WORK / "transaction").exists())

    def test_reject_nonempty_request_and_preserve_contents(self):
        request = INBOX / "request"
        directory(request, 0o755, SERVICE)
        (request / "fixture").write_text("untouched")
        result = self.updater("apply")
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
        self.verify_rollback("verify")

    def test_mutable_program_runs_only_as_service_uid(self):
        put(PROGRAM, b'#!/bin/sh\nid -u; id -g; grep "^NoNewPrivs:" /proc/self/status\n', 0o755, UPDATER)
        rejected = self.updater("start", (0, 0))
        self.assertNotEqual(rejected.returncode, 0, rejected)
        self.assertEqual(rejected.stdout, "")
        result = self.updater("start", SERVICE)
        self.assertEqual(result.returncode, 0, result)
        uid, gid, no_new_privs = result.stdout.splitlines()
        self.assertEqual((uid, gid), tuple(map(str, SERVICE)))
        self.assertEqual(no_new_privs.split()[-1], "1")

    @contextmanager
    def running_daemon(self, port):
        endpoint = f"http://127.0.0.1:{port}/api/auth/status"
        expected = subprocess.check_output([APP_BINARY, "--version"], text=True).split()[-1]
        with subprocess.Popen(
            [UPDATER_BINARY, "start", ids(SERVICE), "127.0.0.1"],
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

    def verify_success(self, port, *verify_args):
        version = subprocess.check_output([APP_BINARY, "--version"], text=True).split()[-1]
        self.switched(version)
        resolved = self.updater("port", SERVICE)
        self.assertEqual(resolved.returncode, 0, resolved)
        self.assertEqual(resolved.stdout.strip(), str(port))
        with self.running_daemon(port):
            ready = self.updater("ready", SERVICE, version)
            self.assertEqual(ready.returncode, 0, ready)
            result = self.updater("verify", UPDATER, *verify_args)
            self.assertEqual(result.returncode, 0, result)
            self.assertEqual((BIN / "version").read_text().strip(), version)
            self.assertEqual((BIN / "status").read_text().strip(), "success")
            self.assertFalse((WORK / "transaction").exists())
            self.assertFalse((WORK / "backup").exists())

    def test_default_port_legacy_verify(self):
        self.verify_success(DEFAULT_PORT)

    def test_custom_port_verified_by_actual_daemon(self):
        self.write_config(CUSTOM_PORT)
        # 'port' uses the same read permissions as start and ready after dropping
        # privileges. In particular, the upgrade account cannot read config.toml.
        forbidden = self.updater("port", UPDATER)
        self.assertNotEqual(forbidden.returncode, 0, forbidden)
        self.assertEqual(forbidden.stdout, "")
        self.verify_success(CUSTOM_PORT, str(CUSTOM_PORT))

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
    APP_BINARY, UPDATER_BINARY = [Path(arg).resolve(strict=True) for arg in sys.argv[1:]]
    unittest.main(argv=sys.argv[:1])
