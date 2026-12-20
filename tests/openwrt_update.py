"""Run offline with python3 tests/openwrt_update.py.

OPENWRT_TEST_USIGN and OPENWRT_TEST_JSONFILTER can specify real tool commands.
"""

import hashlib
import io
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "openwrt-update.sh"
ASSET = "checkin-hub-rs-armv7-unknown-linux-musleabihf.tar.gz"


def executable(path, source):
    path.write_text(source)
    path.chmod(0o755)


def version_binary(version):
    return f"#!/bin/sh\nprintf '%s\\n' 'checkin-hub-rs {version}'\n".encode()


TOOL = r'''#!/usr/bin/env python3
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

root = Path(os.environ["FIXTURE_ROOT"])
tool = Path(sys.argv[0]).name
args = sys.argv[1:]

def record(*event):
    with (root / "events").open("a") as log:
        print(json.dumps(event), file=log)

if tool == "curl":
    url, = (arg for arg in args if arg.startswith(("http://", "https://")))
    record("curl", url)
    responses = json.loads((root / "responses.json").read_text())
    if url not in responses:
        sys.exit(22)
    if url.startswith("http://127.0.0.1:"):
        version = subprocess.check_output(
            [root / "opt/checkin-hub-rs/checkin-hub-rs", "--version"], text=True
        ).split()[-1]
        if (root / "unhealthy").exists() and version == "1.0.1":
            sys.exit(22)
        response = root / "health.json"
        response.write_text(json.dumps({"version": version}))
    else:
        response = root / responses[url]
    for flag in ("-o", "--output"):
        if flag in args:
            shutil.copyfile(response, args[args.index(flag) + 1])
            break
    else:
        sys.stdout.buffer.write(response.read_bytes())
elif tool == "jsonfilter":
    if os.environ.get("FIXTURE_JSONFILTER"):
        command = json.loads(os.environ["FIXTURE_JSONFILTER"])
        os.execvp(command[0], [*command, *args])
    expression = args[args.index("-e") + 1]
    payload = Path(args[args.index("-i") + 1]).read_text() if "-i" in args else sys.stdin.read()
    if not payload:
        sys.exit(1)
    document = json.loads(payload)
    if expression.startswith("@.") and expression[2:] in document:
        value = document[expression[2:]]
        print(json.dumps(value) if isinstance(value, bool) else value)
    else:
        asset, key = re.fullmatch(r'@\.assets\[@\.name="([^"]+)"\]\.(\w+)', expression).groups()
        for item in document["assets"]:
            if item["name"] == asset and key in item:
                print(item[key])
elif tool == "jq":
    document = json.loads(Path(args[-1]).read_text())
    if "--arg" in args:
        asset = args[args.index("--arg") + 2]
        value, = (item["digest"] for item in document["assets"] if item["name"] == asset)
    else:
        field = args[-2].split()[0].removeprefix(".")
        value = document[field]
    print(json.dumps(value) if isinstance(value, bool) else value)
elif tool == "systemctl":
    assert args == ["restart", "checkin-hub-rs.service"], args
    with (root / "service-events").open("a") as log:
        print(args[0], file=log)
elif tool == "usign":
    assert "-V" in args, args
    message = Path(args[args.index("-m") + 1]).read_text()
    record("usign", message)
    if os.environ.get("FIXTURE_USIGN"):
        command = json.loads(os.environ["FIXTURE_USIGN"])
        os.execvp(command[0], [*command, *args])
    key = Path(args[args.index("-p") + 1]).read_text()
    signature = Path(args[args.index("-x") + 1]).read_text()
    if key != "fixture public key" or signature != "fixture signature\n" + message:
        sys.exit(1)
elif tool == "mv":
    if len(args) >= 2:
        source, destination = map(Path, args[-2:])
        if destination == root / "opt/checkin-hub-rs/checkin-hub-rs":
            record("replace", destination.is_file(), source.stat().st_dev == destination.parent.stat().st_dev)
    sys.exit(subprocess.call([os.environ["REAL_MV"], *args]))
elif tool == "stat" and args[:1] == ["-c"] and re.fullmatch(r"[%ug:]+", args[1]):
    uid = "10001" if Path(args[-1]) == root / "opt/checkin-hub-rs/.upgrade/inbox" else "0"
    print(args[1].replace("%u", uid).replace("%g", uid))
elif tool in ("stat", "id", "uname"):
    if tool == "id" and args == ["-u"]:
        print("0")
    elif tool == "uname" and args == ["-m"]:
        print("armv7l")
    else:
        sys.exit(subprocess.call([os.environ["REAL_" + tool.upper()], *args]))
elif tool == "logger":
    record("logger", *args)
elif tool == "sleep":
    pass
else:
    raise AssertionError(tool)
'''


class OpenWrtUpdateTest(unittest.TestCase):
    openwrt = True
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.prefix = self.root / "opt/checkin-hub-rs"
        self.inbox = self.prefix / ".upgrade/inbox"
        self.inbox.mkdir(parents=True, mode=0o700)
        (self.inbox.parent / "release.pub").write_text("fixture public key")
        self.service = self.root / "etc/init.d/checkin-hub-rs"
        self.service.parent.mkdir(parents=True)
        if self.openwrt:
            executable(self.service, '#!/bin/sh\nprintf "%s\\n" "$1" >> "$FIXTURE_ROOT/service-events"\n')
        self.binary = self.prefix / "checkin-hub-rs"
        self.binary.write_bytes(version_binary("1.0.0"))
        self.binary.chmod(0o755)
        self.config = self.prefix / "config.toml"
        self.config.write_text("# fixture config\n")
        tools = self.root / "bin"
        tools.mkdir()
        executable(tools / "fixture-tool", TOOL)
        for tool in ("curl", "jsonfilter", "usign", "mv", "stat", "id", "uname", "logger", "sleep"):
            (tools / tool).symlink_to("fixture-tool")
        self.env = dict(
            os.environ,
            PATH=f"{tools}:{os.defpath}",
            FIXTURE_ROOT=str(self.root),
            **{f"REAL_{tool.upper()}": shutil.which(tool) for tool in ("mv", "stat", "id", "uname")},
        )
        self.usign = shlex.split(os.environ.get("OPENWRT_TEST_USIGN", ""))
        self.secret = self.root / "fixture.sec"
        if self.usign:
            subprocess.run(
                [*self.usign, "-G", "-p", str(self.inbox.parent / "release.pub"), "-s", str(self.secret)],
                check=True,
                capture_output=True,
            )
            self.env["FIXTURE_USIGN"] = json.dumps(self.usign)
        jsonfilter = shlex.split(os.environ.get("OPENWRT_TEST_JSONFILTER", ""))
        if jsonfilter:
            self.env["FIXTURE_JSONFILTER"] = json.dumps(jsonfilter)
        if self.openwrt:
            (self.root / "etc/openwrt_release").touch()
        else:
            unit = self.root / "etc/systemd/system/checkin-hub-rs.service"
            unit.parent.mkdir(parents=True)
            unit.touch()
            usr_bin = self.root / "usr/bin"
            usr_bin.mkdir(parents=True)
            executable(usr_bin / "systemctl", TOOL)
            host_jq = shutil.which("jq")
            if host_jq:
                shutil.copyfile(host_jq, usr_bin / "jq")
                (usr_bin / "jq").chmod(0o755)
            else:
                executable(usr_bin / "jq", TOOL)
        source = SCRIPT.read_text()
        source = re.sub(r"^PATH=.*$", f"PATH={self.env['PATH']}", source, flags=re.M)
        source = re.sub(r"(?<![\w/])/(opt|etc|usr)(?=[/\s]|$)", lambda match: f"{self.root}{match[0]}", source)
        self.script = self.prefix / SCRIPT.name
        executable(self.script, source)
        self.metadata_url = "https://api.github.com/repos/SamProjects/checkin-hub-rs/releases/latest"

    def release(self, version="1.0.1", digest_ok=True, signature_ok=True):
        data = version_binary(version)
        archive = self.root / "release.tar.gz"
        with tarfile.open(archive, "w:gz") as tar:
            member = tarfile.TarInfo("./checkin-hub-rs")
            member.size = len(data)
            member.mode = 0o755
            tar.addfile(member, io.BytesIO(data))
        digest = hashlib.sha256(archive.read_bytes()).hexdigest() if digest_ok else "0" * 64
        repo = self.metadata_url.split("/repos/")[1].split("/releases/")[0]
        url = f"https://github.com/{repo}/releases/download/v{version}/{ASSET}"
        (self.root / "release.json").write_text(json.dumps({
            "tag_name": f"v{version}",
            "draft": False,
            "prerelease": False,
            "assets": [{"name": ASSET, "digest": f"sha256:{digest}", "browser_download_url": url}],
        }))
        self.manifest = f"checkin-hub-rs v{version} {ASSET} {digest}\n"
        signature = "fixture signature\n" + self.manifest if signature_ok else "invalid"
        signature_path = self.root / "release.sig"
        signature_path.write_text(signature)
        if self.usign:
            signed_manifest = self.root / "fixture.manifest"
            signed_manifest.write_text(self.manifest if signature_ok else self.manifest + "changed\n")
            subprocess.run(
                [*self.usign, "-S", "-s", str(self.secret), "-m", str(signed_manifest), "-x", str(signature_path)],
                check=True,
                capture_output=True,
            )
        self.health_url = "http://127.0.0.1:5700/api/auth/status"
        (self.root / "responses.json").write_text(json.dumps({
            self.metadata_url: "release.json",
            url: "release.tar.gz",
            url + ".sig": "release.sig",
            self.health_url: "health.json",
        }))
        return url

    def run_update(self, request=True):
        if request:
            (self.inbox / "request").mkdir()
        result = subprocess.run(
            ["/bin/sh", str(self.script)],
            env=self.env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(self.config.read_text(), "# fixture config\n")
        return result

    def events(self, kind):
        log = self.root / "events"
        if not log.exists():
            return []
        return [
            values for event, *values in map(json.loads, log.read_text().splitlines())
            if event == kind
        ]

    def service_events(self):
        log = self.root / "service-events"
        return log.read_text().splitlines() if log.exists() else []

    def assert_installed(self, version):
        self.assertEqual(self.binary.read_bytes(), version_binary(version))
        self.assertTrue(os.access(self.binary, os.X_OK))

    def test_no_request_leaves_service_and_network_idle(self):
        result = self.run_update(request=False)
        self.assertEqual(result.returncode, 0, result)
        self.assert_installed("1.0.0")
        self.assertEqual(self.events("curl"), [])
        self.assertEqual(self.service_events(), [])

    def test_bad_digest_is_rejected_before_service_change(self):
        url = self.release(digest_ok=False)
        self.run_update()
        self.assert_installed("1.0.0")
        self.assertEqual(self.events("curl"), [[self.metadata_url], [url]])
        self.assertEqual(self.events("replace"), [])
        self.assertEqual(self.service_events(), [])
        self.assertFalse((self.inbox / "request").exists())

    def test_bad_signature_is_rejected_before_service_change(self):
        url = self.release(signature_ok=False)
        result = self.run_update()
        self.assertNotEqual(result.returncode, 0, result)
        self.assert_installed("1.0.0")
        self.assertIn([url + ".sig"], self.events("curl"))
        self.assertEqual(self.events("usign"), [[self.manifest]])
        self.assertEqual(self.events("replace"), [])
        self.assertEqual(self.service_events(), [])

    def test_downgrade_is_rejected_before_download(self):
        self.binary.write_bytes(version_binary("1.0.2"))
        self.release("1.0.1")
        self.run_update()
        self.assert_installed("1.0.2")
        self.assertEqual(self.events("curl"), [[self.metadata_url]])
        self.assertEqual(self.events("replace"), [])
        self.assertEqual(self.service_events(), [])

    def test_atomic_update(self):
        url = self.release()
        result = self.run_update()
        self.assertEqual(result.returncode, 0, result)
        self.assert_installed("1.0.1")
        self.assertEqual(
            self.events("curl"), [[self.metadata_url], [url], [url + ".sig"], [self.health_url]]
        )
        self.assertEqual(self.events("usign"), [[self.manifest]])
        self.assertEqual(self.events("replace"), [[True, True]])
        self.assertEqual(self.service_events(), ["restart"])
        self.assertEqual((self.inbox.parent / "status").read_text().strip(), "success")
        self.assertFalse((self.inbox / "request").exists())

    def test_failed_health_check_restores_old_binary(self):
        self.release()
        (self.root / "unhealthy").touch()
        self.run_update()
        self.assertGreaterEqual(self.events("curl").count([self.health_url]), 2)
        self.assert_installed("1.0.0")
        self.assertEqual(self.events("replace"), [[True, True], [True, True]])
        self.assertEqual(self.service_events(), ["restart", "restart"])
        self.assertEqual((self.inbox.parent / "status").read_text().strip(), "rollback")
        self.assertFalse((self.inbox.parent / "work/transaction").exists())
        self.assertFalse((self.inbox / "request").exists())


class SystemdUpdateTest(OpenWrtUpdateTest):
    openwrt = False


if __name__ == "__main__":
    unittest.main()
