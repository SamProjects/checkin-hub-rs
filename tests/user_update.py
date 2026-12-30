"""Offline signed-build smoke test. Run as a non-root Linux user with a binary path."""
import http.client
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time


def check(binary, writable):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        exe = root / "bin" / "checkin-hub-rs"
        exe.parent.mkdir(mode=0o700)
        shutil.copyfile(binary, exe)
        exe.chmod(0o755)
        if not writable:
            exe.parent.chmod(0o555)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        headers = {"Content-Type": "application/json"}

        def api(path, payload=None):
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            try:
                conn.request("GET" if payload is None else "POST", "/api/" + path,
                             None if payload is None else json.dumps(payload), headers)
                response = conn.getresponse()
                assert response.status == 200, (path, response.status)
                return json.loads(response.read())
            finally:
                conn.close()

        proc = subprocess.Popen([exe, "daemon", "--host", "127.0.0.1", "--port", str(port)],
                                cwd=root, stdout=subprocess.DEVNULL)
        try:
            for _ in range(100):
                try:
                    api("auth/status")
                    break
                except ConnectionRefusedError:
                    time.sleep(.05)
            token = api("auth/setup", {"username": "test", "password": secrets.token_hex(),
                        "setup_code": (root / "data/setup-code").read_text().strip()})
            headers["Authorization"] = "Bearer " + token["token"]
            status = api("system/update/status")
            assert status["enabled"] == writable, status
            print(status)
            if writable:
                work = exe.parent / ".sichen-update"
                (work / "approved-version").write_text("0.0.0")
                (work / "request").mkdir()
                for _ in range(60):
                    if api("system/update/status")["status"] == "failed":
                        break
                    time.sleep(.1)
                assert not (work / "request").exists()
                assert api("system/update/status")["status"] == "failed"
        finally:
            proc.terminate()
            proc.wait(timeout=5)
            exe.parent.chmod(0o700)


if __name__ == "__main__":
    assert os.getuid() != 0
    for mode in [True, False]:
        check(sys.argv[1], mode)
