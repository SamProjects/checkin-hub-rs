"""Offline end-to-end backup check: python3 tests/backup.py target/debug/checkin-hub-rs."""
import hashlib
import json
from pathlib import Path
import secrets
import sqlite3
import subprocess
import sys
import tempfile
import time

from domains import daemon


with tempfile.TemporaryDirectory() as tmp:
    cfg = Path(tmp, "config.toml")
    cfg.write_text(f'[global]\ndata_dir="{tmp}"\nplugins_dir="{tmp}/plugins"\n')
    with daemon(sys.argv[1], cfg, dict(username="owner", password=secrets.token_hex())) as api:
        plan = dict(modules=["tasks"], level=6, before_update=True, encrypt_local=False,
                    targets=[dict(id="local", path="daily", keep=1)])
        tid = api("tasks", dict(name="local", task_type="backup", args=[json.dumps(plan)],
                                cron="0 0 * * *", enabled=True))["id"]
        assert api(f"tasks/{tid}/run", {})["ok"]
        assert any(Path(tmp, "task-backups/daily").iterdir())


with tempfile.TemporaryDirectory() as tmp:
    binary = sys.argv[1]
    root = Path(tmp)
    cfg = root / "config.toml"
    cfg.write_text(f'[global]\ndata_dir="{tmp}"\nplugins_dir="{tmp}/plugins"\n')
    plugin = root / "plugins/nested/example.js"
    plugin.parent.mkdir(parents=True)
    plugin.write_text("// @domains none")
    key = root / "recovery.key"
    public = subprocess.check_output([binary, "backup-keygen", key], text=True).strip()
    user = dict(username="owner", password=secrets.token_hex())
    with daemon(binary, cfg, user) as api:
        api("backups", dict(action="key", password=user["password"], recipient=public))
        account = dict(name="offline", kind="webdav", endpoint="https://127.0.0.1:1/",
                       user="fixture", secret=secrets.token_hex())
        api("backups", dict(action="add", password=user["password"], account=account))
        status = api("backups")
        assert account["secret"] not in str(status)
        local = dict(id="local", path="daily", keep=1)
        plan = dict(modules=["tasks", "env", "admin", "plugins"], level=6,
                    targets=[local], encrypt_local=True)
        task = dict(name="snapshot", task_type="backup", args=[json.dumps(plan)],
                    cron="0 0 * * *", enabled=False)
        tid = api("tasks", task)["id"]
        for _ in range(2):
            assert api(f"tasks/{tid}/run", {})["ok"]
        records = api("backups")["history"]
        assert len(records) == 1
        archive, = (root / "task-backups/daily").glob("*.age")
        sha = hashlib.sha256(archive.read_bytes()).hexdigest()
        assert sha == records[0]["record"]["sha"]
        out = root / "restore"
        subprocess.run([binary, "backup-restore", archive, out, "--key", key,
                        "--sha256", sha], check=True)
        assert (out / "plugins/nested/example.js").read_bytes() == plugin.read_bytes()
        assert not (out / "config.toml").exists()
        with sqlite3.connect(out / "data/checkin.db") as db:
            assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert db.execute("SELECT count(*) FROM tasks").fetchone() == (1,)
            assert db.execute("SELECT count(*) FROM run_logs").fetchone() == (0,)
            assert {k for k, in db.execute("SELECT key FROM settings")} == {
                "auth_username", "auth_password_hash"}
        # An unreachable cloud endpoint must not duplicate a successful local
        # destination when the scheduler retries.
        plan["targets"].append(dict(local, id=status["accounts"][0]["id"]))
        task.update(name="retry", cron="0/15 * * * * *", enabled=True, max_retries=1,
                    retry_cron="* * * * * *", args=[json.dumps(plan)])
        retry_id = api("tasks", task)["id"]
        for _ in range(100):
            current = next(t for t in api("tasks") if t["id"] == retry_id)
            if current["retry_count"] == 1 and not current["active"]:
                break
            time.sleep(.25)
        else:
            raise AssertionError("retry did not run")
        assert len([r for r in api("backups")["history"] if r["task"] == "retry"]) == 1
        assert not list((root / "task-backups").glob(".retry-*"))
    print("PASS: encrypted snapshot, module isolation, retention, restore and scheduled retry")

with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    cfg = root / "config.toml"
    cfg.write_text(f'[global]\ndata_dir="{tmp}"\nplugins_dir="{tmp}/plugins"\n')
    phrase = secrets.token_hex()
    with daemon(binary, cfg, user) as api:
        api("backups", dict(action="passphrase", password=user["password"], passphrase=phrase))
        status = api("backups")
        assert status["password_set"] and phrase not in str(status)
        plan = dict(modules=["tasks","plugins"], zstd=True, level=1, targets=[local], encrypt_local=True)
        plugin = root / "plugins/sample.js"
        plugin.parent.mkdir(exist_ok=True)
        plugin.write_bytes(secrets.token_bytes(180000))
        tid = api("tasks", dict(name="password", task_type="backup", args=[json.dumps(plan)],
                                cron="0 0 * * *", enabled=False))["id"]
        assert api(f"tasks/{tid}/run", {})["ok"]
        archive, = (root / "task-backups/daily").glob("*.tar.zst.enc")
        api("backups", dict(action="passphrase", password=user["password"], passphrase=secrets.token_hex()))
    assert phrase.encode() not in (root / "checkin.db").read_bytes()
    out = root / "restored"
    cmd = [binary, "backup-restore", archive, out]
    assert subprocess.run(cmd, input=b"wrong password\n", capture_output=True).returncode
    assert not out.exists()
    damaged = root / "damaged"
    damaged.write_bytes(archive.read_bytes()[:-1])
    assert subprocess.run([binary, "backup-restore", damaged, out], input=(phrase+"\n").encode(), capture_output=True).returncode
    assert not out.exists()
    subprocess.run(cmd, input=(phrase+"\n").encode(), check=True)
    assert (out / "data/checkin.db").is_file()
    assert (out / "plugins/sample.js").read_bytes() == plugin.read_bytes()
    print("PASS: password backup, rotation and offline recovery")
