"""Offline retries integration test: python3 tests/retries.py target/debug/checkin-hub-rs."""

import secrets
import sys
import tempfile
import time
from datetime import datetime, timedelta, timezone
from pathlib import Path

from domains import daemon, fixture_server


def eventually(read, condition, timeout=18):
    deadline = time.monotonic() + timeout
    while True:
        value = read()
        if condition(value):
            return value
        if time.monotonic() >= deadline:
            raise AssertionError(value)
        time.sleep(0.05)


def daily_starting_after(seconds):
    tick = datetime.now(timezone.utc) + timedelta(seconds=seconds)
    return f"{tick.second} {tick.minute} {tick.hour} * * *"


def logs(api, name):
    return api(f"logs?task={name}")


def notifications(requests, name):
    return [
        entry[1]
        for entry in requests
        if isinstance(entry, tuple)
        and entry[0] == "/retry-notification"
        and entry[1]["title"].endswith(" " + name)
    ]


def write_plugin(plugins, name, success_on):
    (plugins / f"{name}.js").write_text(
        f"""// @domains none
export async function run(ctx) {{
  const attempt = Number(ctx.store.get("attempt") || 0) + 1;
  ctx.store.set("attempt", String(attempt));
  return {{ok: attempt >= {success_on}, summary: "attempt " + attempt}};
}}
"""
    )


def task_payload(name, **options):
    return dict(
        name=name,
        plugin=name,
        task_type="js",
        enabled=True,
        cron=daily_starting_after(3),
        jitter_secs=0,
        **options,
    )


def reject_task(api, payload):
    try:
        api("tasks", payload)
    except AssertionError as exc:
        assert exc.args and exc.args[0][0:2] == ("tasks", 400), exc
    else:
        raise AssertionError(f"invalid retry settings accepted: {payload}")


def check_configuration(api):
    for value in (-1, 11):
        reject_task(api, task_payload(f"invalid-{value}", max_retries=value))
    reject_task(api, task_payload("invalid-cron", max_retries=1, retry_cron="bad cron"))
    reject_task(api, task_payload("missing-cron", max_retries=1))
    omitted = task_payload("default-settings")
    omitted["enabled"] = False
    task_id = api("tasks", omitted)["id"]
    saved = next(task for task in api("tasks") if task["id"] == task_id)
    assert saved["max_retries"] == 0 and saved["retry_cron"] == "", saved
    assert saved["notify_success"] is True and saved["notify_failure"] is True, saved
    for value in (0, 10):
        body = task_payload(f"bound-{value}", max_retries=value, retry_cron="* * * * * *")
        body["enabled"] = False
        task_id = api("tasks", body)["id"]
        saved = next(task for task in api("tasks") if task["id"] == task_id)
        assert saved["max_retries"] == value and saved["retry_cron"] == body["retry_cron"], saved
        assert saved["notify_success"] is True and saved["notify_failure"] is True, saved


def check_scheduler(api, plugins, requests):
    cases = [
        ("retry-success", 2, 2, {}, [False, True], 1),
        ("retry-failure", 50, 2, {}, [False, False, False], 1),
        ("quiet-success", 2, 2, {"notify_success": False}, [False, True], 0),
        ("quiet-failure", 50, 1, {"notify_failure": False}, [False, False], 0),
        ("no-retries", 50, 0, {}, [False], 1),
    ]
    for name, success_on, retries, flags, _, _ in cases:
        write_plugin(plugins, name, success_on)
        api("tasks", task_payload(name, max_retries=retries, retry_cron="* * * * * *", **flags))

    for name, _, _, _, outcomes, count in cases:
        eventually(lambda: logs(api, name), lambda rows: len(rows) >= len(outcomes))
        if count:
            eventually(lambda: notifications(requests, name), lambda messages: len(messages) >= count)
    # Two further retry ticks expose any extra attempts after success or exhaustion.
    time.sleep(2.2)
    for name, _, _, _, outcomes, count in cases:
        rows = list(reversed(logs(api, name)))
        assert [row["ok"] for row in rows] == outcomes, (name, rows)
        for attempt, row in enumerate(rows, 1):
            assert f"attempt {attempt}" in row["output"], row
        messages = notifications(requests, name)
        assert len(messages) == count, (name, messages)
        if messages:
            assert f"attempt {len(outcomes)}" in messages[0]["body"], messages


def prepare_restart(api, plugins, requests):
    names = ("pending-restart", "pending-disabled")
    retry_second = (datetime.now(timezone.utc) + timedelta(seconds=10)).second
    ids = {}
    for name in names:
        write_plugin(plugins, name, 2)
        payload = task_payload(name, max_retries=2, retry_cron=f"{retry_second} * * * * *")
        ids[name] = api("tasks", payload)["id"]

    def selected():
        return {row["name"]: row for row in api("tasks") if row["name"] in names}

    pending = eventually(
        selected, lambda rows: len(rows) == 2 and all(row["retry_at"] for row in rows.values())
    )
    for row in pending.values():
        assert row["retry_count"] == 0, row
        assert datetime.fromisoformat(row["retry_at"]).second == retry_second, row
    assert all(not notifications(requests, name) for name in names)
    api(f"tasks/{ids[names[1]]}/toggle", {"enabled": False})
    disabled = selected()[names[1]]
    assert disabled["enabled"] is False and disabled["retry_at"] is None, disabled
    return names


def check_resumed(api, names, requests):
    resumed, disabled = names
    rows = eventually(lambda: logs(api, resumed), lambda entries: len(entries) >= 2)
    assert [row["ok"] for row in reversed(rows)] == [False, True], rows
    assert len(logs(api, disabled)) == 1
    assert not notifications(requests, disabled)
    messages = eventually(lambda: notifications(requests, resumed), lambda entries: entries)
    assert len(messages) == 1 and "attempt 2" in messages[0]["body"], messages


def main(binary):
    with tempfile.TemporaryDirectory() as tmp, fixture_server() as fixture:
        origin, _, requests = fixture
        root = Path(tmp)
        plugins = root / "plugins"
        plugins.mkdir()
        config = root / "demo.toml"
        config.write_text(f'[global]\ntimezone="UTC"\ndata_dir="{root}"\nplugins_dir="{plugins}"\n')
        user = {"username": "fixture", "password": secrets.token_hex()}
        with daemon(binary, config, user) as api:
            api(
                "notify",
                {"bark": {"enabled": True, "url": origin + "/retry-notification"}},
                method="PUT",
            )
            check_configuration(api)
            check_scheduler(api, plugins, requests)
            names = prepare_restart(api, plugins, requests)
        with daemon(binary, config, user) as api:
            check_resumed(api, names, requests)
    print("通过：失败重试、成功停止和独立通知开关")


if __name__ == "__main__":
    main(sys.argv[1])
