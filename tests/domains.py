"""Offline domain policy check: python3 tests/domains.py target/release/checkin-hub-rs."""

import http.client
import json
import re
import secrets
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread


@contextmanager
def fixture_server():
    responses = {}
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            requests.append(self.path)
            if self.path not in responses:
                self.send_error(404)
                return
            self.send_response(200)
            self.end_headers()
            self.wfile.write(responses[self.path].encode("utf-8"))

        def log_message(self, format, *args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", responses, requests
        finally:
            server.shutdown()
            thread.join()


@contextmanager
def daemon(binary, config):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]

    def request(path, payload=None, *, method=None, token=""):
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
        try:
            connection.request(
                method or ("GET" if payload is None else "POST"),
                "/api/" + path,
                None if payload is None else json.dumps(payload),
                {
                    "Content-Type": "application/json",
                    "Authorization": "Bearer " + token,
                },
            )
            response = connection.getresponse()
            raw = response.read()
            assert response.status == 200, (path, response.status, raw)
            return json.loads(raw)
        finally:
            connection.close()

    with tempfile.TemporaryFile() as output:
        process = subprocess.Popen(
            [
                binary,
                "-c",
                str(config),
                "daemon",
                "--host",
                "127.0.0.1",
                "--port",
                str(port),
            ],
            stdout=output,
            stderr=subprocess.STDOUT,
        )
        try:
            for _ in range(100):
                try:
                    request("auth/status")
                    break
                except ConnectionRefusedError:
                    if process.poll() is not None:
                        break
                    time.sleep(0.03)
            else:
                raise AssertionError("Daemon failed to listen")
            if process.poll() is not None:
                output.seek(0)
                raise AssertionError(output.read().decode(errors="replace"))
            token = request(
                "auth/setup",
                {
                    "username": "fixture",
                    "password": secrets.token_hex(),
                    "setup_code": (config.parent / "setup-code").read_text().strip(),
                },
            )["token"]

            def api(path, payload=None, *, method=None):
                return request(path, payload, method=method, token=token)

            yield api
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def review(response, expected_domains):
    assert set(response) == {"ok", "review"} and response["ok"] is False, response
    approvals = {}
    for item in response["review"]:
        assert set(item) == {"name", "domains", "sha256"}, item
        name = item["name"]
        assert name not in approvals and name in expected_domains, response
        assert item["domains"] == expected_domains[name], item
        assert re.fullmatch(r"[0-9a-f]{64}", item["sha256"]), item
        approvals[name] = item["sha256"]
    assert approvals.keys() == expected_domains.keys(), response
    assert len(set(approvals.values())) == len(approvals), response
    return approvals


def script(domain, summary):
    return (
        f"// @domains {domain}\n"
        f"export async function run(ctx) {{ return {{ok:true,summary:{json.dumps(summary)}}}; }}\n"
    )


def check_single_subscription(api, origin, responses, plugins):
    source = script("first.example", "single fixture")
    responses["/source.js"] = source
    subscription = api(
        "subscriptions",
        {"name": "single", "url": origin + "/source.js", "auto_add_cron": False},
    )["id"]
    sync = f"subscriptions/{subscription}/sync"
    dest = plugins / "single.js"
    domains = {"single.js": ["first.example"]}
    approval = review(api(sync, method="POST"), domains)["single.js"]
    assert not dest.exists()

    # The original approval must fail even if the declared domains are unchanged.
    updated = source + "// changed before approval\n"
    responses["/source.js"] = updated
    pending = review(api(sync, {"approvals": [approval]}), domains)["single.js"]
    assert pending != approval
    assert not dest.exists()
    assert api(sync, {"approvals": [pending]})["ok"] is True
    assert dest.read_bytes() == updated.encode()


def check_manifest_subscription(api, origin, responses, plugins):
    sources = {
        "first.js": script("first.example", "first"),
        "second.js": script("none", "second"),
    }
    for name, source in sources.items():
        responses[f"/{name}"] = source
    responses["/manifest.json"] = json.dumps(
        [
            {
                "name": f"manifest-{name}",
                "url": f"{origin}/{name}",
                "plugin": name.removesuffix(".js"),
                "cron": "0 0 29 2 *",
                "jitter_secs": 0,
            }
            for name in sources
        ]
    )
    subscription = api(
        "subscriptions", {"name": "manifest", "url": origin + "/manifest.json"}
    )["id"]
    sync = f"subscriptions/{subscription}/sync"
    existing_tasks = api("tasks")
    domains = {"first.js": ["first.example"], "second.js": []}
    approvals = review(api(sync, method="POST"), domains)
    assert all(not (plugins / name).exists() for name in sources)
    assert api("tasks") == existing_tasks

    first = approvals["first.js"]
    second = approvals["second.js"]
    for rejected in ([first], [first, second, "f" * 64]):
        assert review(api(sync, {"approvals": rejected}), domains) == approvals
        assert all(not (plugins / name).exists() for name in sources)
        assert api("tasks") == existing_tasks

    # A late change in the second script must prevent installing even the first.
    sources["second.js"] += "// changed after manifest review\n"
    responses["/second.js"] = sources["second.js"]
    updated = review(api(sync, {"approvals": [first, second]}), domains)
    assert updated["first.js"] == first and updated["second.js"] != second
    assert all(not (plugins / name).exists() for name in sources)
    assert api("tasks") == existing_tasks

    assert api(sync, {"approvals": [updated["second.js"], first]})["ok"] is True
    for name, source in sources.items():
        assert (plugins / name).read_bytes() == source.encode()
    tasks = api("tasks")
    assert {task["name"] for task in tasks} >= {f"manifest-{name}" for name in sources}


def check_script_edit(api, plugins):
    dest = plugins / "single.js"
    original = dest.read_bytes()
    edited = script("edited.example", "first edit")
    body = {"name": "single", "content": edited}
    domains = {"single.js": ["edited.example"]}
    approval = review(api("scripts", body), domains)["single.js"]
    assert dest.read_bytes() == original

    edited += "// changed after edit review\n"
    body["content"] = edited
    pending = review(api("scripts", dict(body, approvals=[approval])), domains)["single.js"]
    assert pending != approval
    assert dest.read_bytes() == original
    assert api("scripts", dict(body, approvals=[pending]))["ok"] is True
    assert dest.read_bytes() == edited.encode()


def check_runtime(api, requests):
    result = api("tasks/1/run", method="POST")
    assert result["ok"] is False and "安全警报" in result["output"], result
    logs = api("logs?task=domain-fixture")
    assert len(logs) == 1 and not logs[0]["ok"] and "安全警报" in logs[0]["output"], logs
    assert "/runtime-probe" not in requests, requests


def main(binary):
    with tempfile.TemporaryDirectory() as directory, fixture_server() as fixture:
        origin, responses, requests = fixture
        responses["/runtime-probe"] = "loopback fixture"
        config = Path(directory, "demo.toml")
        plugins = Path(directory, "scripts")
        config.write_text(
            f"""[global]
data_dir="{directory}"
plugins_dir="{plugins}"
[[tasks]]
name="domain-fixture"
type="js"
plugin="no-network"
enabled=false
cron="0 0 * * *"
"""
        )
        plugins.mkdir()
        (plugins / "no-network.js").write_text(
            f"""// @domains none
export async function run(ctx) {{
  try {{
    await ctx.http.get({json.dumps(origin + "/runtime-probe")});
  }} catch (error) {{
    return {{ok:true,summary:"caught the rejected request"}};
  }}
  return {{ok:true,summary:"request reached the fixture"}};
}}
"""
        )
        with daemon(binary, config) as api:
            check_single_subscription(api, origin, responses, plugins)
            check_manifest_subscription(api, origin, responses, plugins)
            check_script_edit(api, plugins)
            check_runtime(api, requests)
    print("通过：订阅和编辑审批、内容变更拒绝、运行时网络拦截与安全警报")


if __name__ == "__main__":
    main(sys.argv[1])
