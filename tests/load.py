"""Linux local smoke/load test. Run from repo root, no external accounts."""
import concurrent.futures
import http.client
import json
from pathlib import Path
import secrets
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time


def benchmark(binary, count):
    with tempfile.TemporaryDirectory() as tmp:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        config = Path(tmp, "test.toml")
        config.write_text(f'[global]\ndata_dir="{tmp}"\n' + "".join(
            f'[[tasks]]\nname="demo-{i}"\ntype="js"\nplugin="hello"\n'
            'cron="0 0 1 1 *"\nenabled=false\n' for i in range(count)))
        process = subprocess.Popen([binary, "-c", str(config), "daemon",
                                    "--host", "127.0.0.1", "--port", str(port)],
                                   stdout=subprocess.DEVNULL)
        headers = {"Content-Type": "application/json"}

        def request(path, payload=None):
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
            try:
                conn.request("GET" if payload is None else "POST", "/api/" + path,
                             None if payload is None else json.dumps(payload), headers)
                response = conn.getresponse()
                assert response.status == 200, (path, response.status)
                return json.loads(response.read())
            finally:
                conn.close()

        try:
            for _ in range(100):
                try:
                    assert not request("auth/status")["initialized"]
                    break
                except ConnectionRefusedError:
                    time.sleep(.05)
            else:
                raise RuntimeError("startup timeout")
            token = request("auth/setup", {"username": "test", "password": secrets.token_hex(),
                "setup_code": Path(tmp, "setup-code").read_text().strip()})
            headers["Authorization"] = "Bearer " + token["token"]
            tasks = request("tasks")
            assert len(tasks) == count
            barrier = threading.Barrier(count)

            def run(task):
                barrier.wait(timeout=10)
                result = request(f"tasks/{task['id']}/run", {})
                assert result["ok"], result

            start = time.monotonic()
            with concurrent.futures.ThreadPoolExecutor(count) as pool:
                list(pool.map(run, tasks))
            elapsed = time.monotonic() - start
            assert request("dashboard")["today_success"] == count
            status = Path(f"/proc/{process.pid}/status").read_text()
            peak = int(status.split("VmHWM:")[1].split()[0])
            print(f"{binary}: {count} requests, {elapsed:.3f}s, peak RSS {peak} KiB")
            return peak
        finally:
            process.send_signal(signal.SIGINT)
            process.wait(timeout=5)


if __name__ == "__main__":
    peak = benchmark(sys.argv[1] if len(sys.argv) > 1 else "target/release/checkin-hub-rs",
                     int(sys.argv[2]) if len(sys.argv) > 2 else 64)
    if peak >= 10240:
        sys.exit("Peak RSS exceeds target")
