"""Offline privacy check: python3 tests/privacy.py target/release/checkin-hub-rs."""

import http.client
import json
import secrets
import signal
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path


@contextmanager
def serve(binary, config):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    p = subprocess.Popen(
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
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )

    def api(path, payload=None, token="", method=None):
        c = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
        try:
            c.request(
                method or ("GET" if payload is None else "POST"),
                "/api/" + path,
                None if payload is None else json.dumps(payload),
                {
                    "Content-Type": "application/json",
                    "Authorization": "Bearer " + token,
                },
            )
            r = c.getresponse()
            assert r.status == 200, (path, r.status)
            return json.loads(r.read())
        finally:
            c.close()

    try:
        for _ in range(100):
            try:
                api("auth/status")
                break
            except ConnectionRefusedError:
                time.sleep(0.03)
        yield api
    finally:
        p.send_signal(signal.SIGINT)
        output, _ = p.communicate(timeout=5)
        assert b"fixture-test-private-value" not in output


with tempfile.TemporaryDirectory() as tmp:
    config = Path(tmp, "demo.toml")
    config.write_text(f"""[global]
data_dir="{tmp}"
plugins_dir="{tmp}/scripts"
plugin_env={{ sample=["ALLOWED"] }}
[[tasks]]
name="private-test"
type="js"
plugin="sample"
enabled=false
cron="0 0 * * *"
""")
    plugins = Path(tmp, "scripts")
    plugins.mkdir()
    (plugins / "sample.js").write_text("""// @domains none
// @fields ALLOWED,UNUSED
export async function run(ctx) {
  const demo = ctx.env.ALLOWED;
  if (!demo || ctx.env.UNUSED) return {ok:false,summary:'field mismatch'};
  ctx.log.info(demo);
  ctx.store.set('marker',demo);
  return {ok:true,summary:demo,details:demo};
}""")
    user = {"username": "fixture", "password": secrets.token_hex()}
    fixture = "fixture-test-private-value"
    with serve(sys.argv[1], config) as api:
        token = api(
            "auth/setup",
            dict(user, setup_code=Path(tmp, "setup-code").read_text().strip()),
        )["token"]
        for key in ["ALLOWED", "UNUSED"]:
            api("envs", dict(name=key, value=fixture, enabled=True), token)
        envs = api("envs", token=token)
        assert not any("value" in row for row in envs)
        row = envs[0]
        api("envs/" + str(row["id"]), dict(row, remark="updated"), token, "PUT")
        result = api("tasks/1/run", {}, token)
        assert result["ok"] and fixture not in str(result) and "已隐藏" in str(result)
        assert fixture not in str(api("logs", token=token))
        api(
            "notify",
            dict(telegram=dict(enabled=False, bot_token=fixture, chat_id="demo")),
            token,
            "PUT",
        )
        api(
            "notify",
            dict(bark=dict(enabled=False, url="https://example.invalid/" + fixture)),
            token,
            "PUT",
        )
        channels = api("notify", token=token)
        assert channels == {"channels": {"telegram": False, "bark": False}}
        api("notify", dict(bark=None), token, "PUT")
        assert api("notify", token=token) == {"channels": {"telegram": False}}
        api("auth/logout", {}, token)
        assert not api("auth/status", token=token)["authenticated"]
    with serve(sys.argv[1], config) as api:
        token = api("auth/login", user)["token"]
        assert api("tasks/1/run", {}, token)["ok"]
        assert api("notify", token=token) == {"channels": {"telegram": False}}
    for file in Path(tmp).glob("checkin.db*"):
        assert fixture.encode() not in file.read_bytes()
    print(
        "PASS: environment grants, value preservation, redaction, notifications, session revocation and encrypted restart"
    )
