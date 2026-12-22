"""Offline domain policy check: python3 tests/domains.py target/release/checkin-hub-rs."""

import http.client
import json
import re
import secrets
import socket
import sqlite3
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

        def do_POST(self):
            message = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            requests.append((self.path, message))
            self.send_response(200)
            self.end_headers()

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
def daemon(binary, config, user):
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
            setup = config.parent / "setup-code"
            if request("auth/status")["initialized"]:
                token = request("auth/login", user)["token"]
            else:
                token = request(
                    "auth/setup", dict(user, setup_code=setup.read_text().strip())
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

    responses["/source.js"] = updated + "// approved domain, new code\n"
    assert api(sync, method="POST")["ok"] is True
    assert dest.read_text() == responses["/source.js"]

    # A different URL requires fresh approval even for identical bytes.
    responses["/other.js"] = updated
    api(
        f"subscriptions/{subscription}",
        {"name": "single", "url": origin + "/other.js", "auto_add_cron": False},
        method="PUT",
    )
    approval = review(api(sync, method="POST"), domains)["single.js"]
    assert approval != pending
    assert review(api(sync, {"approvals": [pending]}), domains) == {"single.js": approval}
    assert dest.read_text() == responses["/source.js"]
    assert api(sync, {"approvals": [approval]})["ok"] is True
    assert dest.read_text() == updated
    return subscription


def check_domain_reductions(api, subscription, responses, plugins):
    sync = f"subscriptions/{subscription}/sync"
    dest = plugins / "single.js"
    both = script("first.example, second.example", "two approved domains")
    responses["/other.js"] = both
    approval = review(
        api(sync, method="POST"), {"single.js": ["first.example", "second.example"]}
    )
    assert api(sync, {"approvals": list(approval.values())})["ok"] is True
    assert dest.read_text() == both

    for domains, summary in (
        ("first.example", "removed second domain"),
        ("none", "removed last domain"),
    ):
        source = script(domains, summary)
        responses["/other.js"] = source
        assert api(sync, method="POST")["ok"] is True
        assert dest.read_text() == source

    # Removing permissions shrinks the stored approval. Even a formerly approved
    # script needs fresh approval to add those domains back.
    responses["/other.js"] = both
    pending = review(
        api(sync, method="POST"), {"single.js": ["first.example", "second.example"]}
    )
    assert "@domains none" in dest.read_text()
    assert api(sync, {"approvals": list(pending.values())})["ok"] is True
    assert dest.read_text() == both

    responses["/other.js"] = script("first.example, third.example", "domain replacement")
    review(api(sync, method="POST"), {"single.js": ["first.example", "third.example"]})
    assert dest.read_text() == both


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

    task = next(task for task in tasks if task["name"] == "manifest-first.js")
    edited = dict(task, cron="17 13 * * *", jitter_secs=7, jitter_unit="m", enabled=False)
    api(f"tasks/{task['id']}", edited, method="PUT")

    responses["/first.js"] += "// same domains\n"
    responses["/second.js"] = script("added.example", "new capability")
    pending = review(api(sync, method="POST"), {"second.js": ["added.example"]})
    for name, source in sources.items():
        assert (plugins / name).read_text() == source
    assert api(sync, {"approvals": list(pending.values())})["ok"] is True
    assert api(sync, method="POST")["ok"] is True
    assert (plugins / "first.js").read_text() == responses["/first.js"]

    entries = json.loads(responses["/manifest.json"])
    entries[1]["url"] = origin + "/replacement.js"
    responses["/manifest.json"] = json.dumps(entries)
    responses["/replacement.js"] = responses["/second.js"]
    pending = review(api(sync, method="POST"), {"second.js": ["added.example"]})
    assert api(sync, {"approvals": list(pending.values())})["ok"] is True

    installed_tasks = api("tasks")
    assert {row["id"] for row in installed_tasks} == {row["id"] for row in tasks}
    preserved = next(row for row in installed_tasks if row["id"] == task["id"])
    for field in ("cron", "jitter_secs", "jitter_unit", "enabled"):
        assert preserved[field] == edited[field], preserved
    return subscription


def check_script_edit(api, plugins):
    dest = plugins / "editor.js"
    original = script("none", "local script").encode()
    dest.write_bytes(original)
    edited = script("edited.example", "first edit")
    body = {"name": "editor", "content": edited}
    domains = {"editor.js": ["edited.example"]}
    approval = review(api("scripts", body), domains)["editor.js"]
    assert dest.read_bytes() == original

    edited += "// changed after edit review\n"
    body["content"] = edited
    pending = review(api("scripts", dict(body, approvals=[approval])), domains)["editor.js"]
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


def enable_automatic_sync(api, subscription, origin):
    payload = {
        "name": "single",
        "url": origin + "/other.js",
        "auto_add_cron": False,
        "auto_sync": True,
    }
    api(f"subscriptions/{subscription}", payload, method="PUT")
    api("notify", {"bark": {"enabled": True, "url": origin + "/notification"}}, method="PUT")


EXPIRED_SYNC = "2000-01-01T00:00:00+00:00"


def expire_sync(config, subscription):
    with sqlite3.connect(config.parent / "checkin.db") as database:
        database.execute(
            "UPDATE subscriptions SET last_sync_at=? WHERE id=?",
            (EXPIRED_SYNC, subscription),
        )


def bark_notifications(requests):
    return [
        item[1]
        for item in requests
        if isinstance(item, tuple) and item[0] == "/notification"
    ]


def main(binary):
    with tempfile.TemporaryDirectory() as directory, fixture_server() as fixture:
        origin, responses, requests = fixture
        user = {"username": "fixture", "password": secrets.token_hex()}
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
        with daemon(binary, config, user) as api:
            single = check_single_subscription(api, origin, responses, plugins)
            check_domain_reductions(api, single, responses, plugins)
            manifest = check_manifest_subscription(api, origin, responses, plugins)
            check_script_edit(api, plugins)
            check_runtime(api, requests)
        with daemon(binary, config, user) as api:
            assert api(f"subscriptions/{manifest}/sync", method="POST")["ok"] is True
            enable_automatic_sync(api, single, origin)
        expire_sync(config, single)
        reduced = script("none", "automatic permission reduction")
        responses["/other.js"] = reduced
        dest = plugins / "single.js"
        with daemon(binary, config, user) as api:
            for _ in range(100):
                row = next(row for row in api("subscriptions") if row["id"] == single)
                if row["last_sync_at"] != EXPIRED_SYNC and dest.read_text() == reduced:
                    break
                time.sleep(0.1)
            else:
                raise AssertionError((row, requests))
            assert row["auto_sync"] is True
            assert not (row.get("last_status") or "").startswith("待授权"), row
            assert not bark_notifications(requests), requests

        expire_sync(config, single)
        responses["/other.js"] = script("changed.example", "requires consent")
        with daemon(binary, config, user) as api:
            for _ in range(100):
                row = next(row for row in api("subscriptions") if row["id"] == single)
                notifications = bark_notifications(requests)
                if (row.get("last_status") or "").startswith("待授权") and notifications:
                    break
                time.sleep(0.1)
            else:
                raise AssertionError((row, requests))
            assert row["auto_sync"] is True
            assert dest.read_text() == reduced
            assert any("待授权" in json.dumps(msg, ensure_ascii=False) for msg in notifications)

    print("通过：订阅权限、自动同步待授权通知、任务设置保留、脚本编辑和运行时拦截")


if __name__ == "__main__":
    main(sys.argv[1])
