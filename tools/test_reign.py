"""Exercise the packaged, isolated Rift service using Reign's own test harness."""

import http.client
import json
import os
import platform
import re
import secrets
import subprocess
import sys
import tempfile
import time
from contextlib import closing, contextmanager
from pathlib import Path
from urllib.parse import parse_qs, urlencode, urlsplit

ROOT = Path(__file__).resolve().parents[1]
SERVICE = ROOT / "server/reign"
REIGN = Path(os.environ.get("REIGN_SOURCE", ROOT.parent / "Reign")).resolve()
BIN = Path(os.environ.get("REIGN_BIN", REIGN / "target/debug")).resolve()
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
sys.dont_write_bytecode = True
sys.path.insert(0, str(REIGN / "tests"))
import e2e
import portal
from services import HOME, exported, free_port, import_file, wait_for


@contextmanager
def running(cmd, **kw):
    with subprocess.Popen(cmd, **kw) as child:
        try:
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=12)
                except subprocess.TimeoutExpired:
                    child.kill()


def package(tmp):
    if "RIFT_TEST_PACKAGE" in os.environ:
        pack = Path(os.environ["RIFT_TEST_PACKAGE"])
        return (SERVICE / "publisher.pub").read_text().strip(), pack.read_bytes()
    tool = BIN / "reign-pack"
    arch = {"aarch64": "arm64", "arm64": "arm64", "x86_64": "amd64"}[platform.machine()]
    system = {"Darwin": "macos", "Linux": "linux"}[platform.system()]
    key = tmp / "temporary.pk8"
    pub = subprocess.check_output([tool, "keygen", "--key", key], text=True).strip()
    dest = tmp / "fixture.reign"
    binary = os.getenv("RIFT_TEST_SERVICE", TARGET / "debug/rift-reign-server")
    subprocess.run(
        [
            tool,
            "pack",
            "--key",
            key,
            "--dir",
            SERVICE,
            "--target",
            f"{system}-{arch}",
            "--binary",
            binary,
            "--out",
            dest,
        ],
        check=True,
    )
    # Same service ABI, different signed deployments. The invalid migration must
    # fail before registration and leave the previous database intact.
    if os.getenv("RIFT_TEST_DESKTOP") != "1" and os.getenv("RIFT_TEST_MOBILE") != "1":
        stage = tmp / "deployment"
        stage.mkdir()
        (stage / "clients.toml").write_bytes((SERVICE / "clients.toml").read_bytes())
        for release, schema in (("998.0.0", 1), ("999.0.0", 2)):
            text = re.sub(
                r'^release = "[^"]+"',
                f'release = "{release}"',
                (SERVICE / "service.toml").read_text(),
                flags=re.MULTILINE,
            )
            (stage / "service.toml").write_text(
                text.replace("schema_version = 1", f"schema_version = {schema}")
            )
            subprocess.run(
                [
                    tool,
                    "pack",
                    "--key",
                    key,
                    "--dir",
                    stage,
                    "--target",
                    f"{system}-{arch}",
                    "--binary",
                    binary,
                    "--out",
                    tmp / (release + ".reign"),
                ],
                check=True,
            )
    key.unlink()
    return pub, dest.read_bytes()


@contextmanager
def instance(tmp, pub):
    port = free_port()
    origin = f"http://localhost:{port}"
    env = {k: v for k, v in os.environ.items() if not k.startswith(("REIGN_", "RIFT_"))}
    portal.configure(env, port)
    env["REIGN_ROUTE_PORT"] = str(port)
    (tmp / "plugins").mkdir()
    (tmp / "reign.toml").write_text(
        f'issuer = "{origin}"\nbind = "127.0.0.1:{port}"\n'
        'database = "data/reign.sqlite3"\nmodule_dir = "plugins"\n'
        'route_bind = "127.0.0.1:0"\nservice_bind = "127.0.0.1:0"\n'
        f'publishers = ["{pub}"]\n'
    )
    password = secrets.token_urlsafe(25)
    host = BIN / "reign"
    subprocess.run(
        [host, "init"],
        cwd=tmp,
        env=env,
        input=password + "\n",
        text=True,
        stdout=subprocess.DEVNULL,
        timeout=30,
        check=True,
    )
    profile = tmp / "test.portal"
    with profile.open("xb") as out:
        subprocess.run(
            [host, "portal-create", "rift-test", "--management", "--address", env["REIGN_ROUTE_BIND"]],
            cwd=tmp,
            env=env,
            stdout=out,
            check=True,
        )
    with running([host, "serve"], cwd=tmp, env=env) as server:
        for _ in range(100):
            assert server.poll() is None
            if not subprocess.run(
                [host, "health"], cwd=tmp, env=env, check=False, capture_output=True, timeout=4
            ).returncode:
                break
            time.sleep(0.1)
        else:
            raise TimeoutError("Reign readiness")
        cmd = [BIN / "reign-portal", "--profile", profile]
        tcp = os.getenv("RIFT_TEST_TCP") == "1"
        if tcp:
            cmd.append("--tcp")
        with running(cmd, cwd=tmp, env=env) as adapter:
            admin = e2e.Browser(origin)
            for _ in range(100):
                assert adapter.poll() is None
                try:
                    info = admin.call("/.well-known/oauth-authorization-server")
                    assert info["issuer"] == origin and info["route_dial_address"] == env["REIGN_ROUTE_BIND"]
                    assert bool(info.get("route_tcp_only", False)) == tcp
                    break
                except ConnectionError:
                    time.sleep(0.1)
            else:
                raise TimeoutError("Reign Portal readiness")
            yield admin, admin.login("admin", password)


def approve(browser, url, user_code):
    endpoint = urlsplit(url)
    assert f"{endpoint.scheme}://{endpoint.netloc}" == browser.origin
    if user_code:
        assert endpoint.path == "/device"
        form = e2e.Inputs(browser.call("/device?" + urlencode({"user_code": user_code}))).values
        browser.call("/device", dict(form, decision="allow"))
        return
    params = parse_qs(endpoint.query)
    assert endpoint.path == "/oauth/authorize" and params["code_challenge_method"] == ["S256"]
    assert set(params["scope"][0].split()) == {
        "profile",
        "offline_access",
        "rift:connect",
        "rift:sync",
        "rift:manage",
    }
    form = e2e.Inputs(browser.call(endpoint.path + "?" + endpoint.query)).values
    callback = urlsplit(browser.call(endpoint.path, dict(form, decision="allow"), 303))
    assert callback.hostname == "127.0.0.1" and callback.path == "/auth/callback"
    assert callback.port and callback._replace(query="").geturl() == params["redirect_uri"][0]
    with closing(http.client.HTTPConnection(callback.hostname, callback.port, timeout=30)) as http_local:
        http_local.request("GET", callback.path + "?" + callback.query)
        assert http_local.getresponse().status == 200


def lifecycle(work, admin, csrf, backups):
    for action in ["upgrade", "rollback", "failed", "readonly", "writable", "backup", "restore"]:
        flag = work / action
        if not flag.is_file():
            continue
        if action in ("upgrade", "failed"):
            version = "998.0.0" if action == "upgrade" else "999.0.0"
            ticket = import_file(admin, csrf, (work / (version + ".reign")).read_bytes())
            form = e2e.Inputs(admin.call(f"{HOME}?preview={ticket}")).values
            admin.call(HOME + "/action", dict(form, action="install"), 303)
            expected = version if action == "upgrade" else "已恢复原版本"
            wait_for(admin, lambda page, expected=expected: expected in page and "运行中" in page)
        elif action == "rollback":
            form = e2e.Inputs(admin.call(HOME)).values
            admin.call(HOME + "/action", dict(form, action=action), 303)
            wait_for(admin, lambda page: "运行中" in page and "回滚" in page)
        else:
            page = admin.call("/admin/data?service=rift")
            assert "SQLite · 结构 1" in page
            values = e2e.Inputs(page).values
            form = {k: values[k] for k in ("csrf", "service", "generation")}
            if action in ("readonly", "writable"):
                admin.call("/admin/data/config", {**form, "value.read_only": "bad"}, 400)
                admin.call(
                    "/admin/data/config", {**form, "value.read_only": str(action == "readonly").lower()}, 303
                )
            elif action == "backup":
                admin.call("/admin/data/action", dict(form, action="backup"), 303)
            else:
                admin.call(
                    "/admin/data/action",
                    dict(form, action="restore", backup=backups.pop(), confirm="rift"),
                    303,
                )
            wait_for(admin, lambda page: "运行中" in page)
            if action == "backup":
                page = admin.call("/admin/data?service=rift")
                assert "手动" in page
                backups.append(e2e.Inputs(page).values["backup"])
        print("Reign lifecycle", action, "OK", flush=True)
        flag.unlink()


def audit_check(admin):
    events = exported(admin, "/admin/audit/download?service=rift")
    writes = [e for e in events if e["source"] == "service" and e["result"] == "success"]
    assert {e["action"] for e in writes} >= {
        "device.bootstrap",
        "device.pair",
        "device.revoke",
        "device.invite",
        "library.write",
    }
    hit = next(e for e in writes if e["action"] == "library.write")
    assert hit["target"] == "library.put"
    query = urlencode({"request": hit["request_id"], "service": "rift"})
    trace = exported(admin, "/admin/logs/download?" + query)
    assert {t["source"] for t in trace} >= {"route", "sdk"}
    assert all(t["request_id"] == hit["request_id"] for t in trace)
    logs = exported(admin, "/admin/logs/download?service=rift")
    text = json.dumps([logs, events])
    for value in (
        "owner-desk",
        "guest-phone",
        "server-1.invalid",
        "synthetic-host",
        "only-on-source",
        "dev-group",
        "access_token",
        "refresh_token",
        "rift2.",
    ):
        assert value not in text
    print("Audit and log correlation without connection contents OK", flush=True)


def exercise(tmp):
    public, data = package(tmp)
    with instance(tmp, public) as (admin, csrf):
        import_file(admin, csrf, data[:-1] + bytes([data[-1] ^ 1]), status=400)
        preview = import_file(admin, csrf, data)
        fields = e2e.Inputs(admin.call(f"{HOME}?preview={preview}")).values
        assert fields["service"] == "rift"
        admin.call(HOME + "/action", dict(fields, action="install"), 303)
        wait_for(admin, lambda html: "运行中" in html)
        print("Signature, installation and registration OK", flush=True)
        secret = secrets.token_urlsafe(28)
        admin.call(
            "/admin/users",
            {
                "username": "member",
                "password": secret,
                "display_name": "Member",
                "role": "member",
                "csrf": csrf,
            },
            303,
        )
        member = e2e.Browser(admin.origin)
        member.login("member", secret)
        cmd = [
            "cargo",
            "test",
            "--locked",
            "-p",
            "rift-account",
            "--features",
            "client",
            "--lib",
            "client::integration::cross_device",
            "--",
            "--ignored",
            "--nocapture",
        ]
        desktop = os.getenv("RIFT_TEST_DESKTOP") == "1"
        mobile = os.getenv("RIFT_TEST_MOBILE") == "1"
        if mobile:
            cmd = [
                "cargo",
                "test",
                "--locked",
                "-p",
                "rift-mobile",
                "--features",
                "online",
                "--lib",
                "account::tests::mobile_sync",
                "--",
                "--ignored",
                "--nocapture",
            ]
        if desktop:
            cmd = [
                "cargo",
                "test",
                "--locked",
                "-p",
                "rift-app",
                "--features",
                "online",
                "--lib",
                "reign::tests::desktop_login_pair_and_sign_out",
                "--",
                "--ignored",
                "--nocapture",
            ]
        env = dict(os.environ, RIFT_TEST_DATA=str(tmp), RIFT_TEST_REIGN=admin.origin)
        approvals = 0
        backups = []
        env["RIFT_TEST_LIFECYCLE"] = "1" if (tmp / "998.0.0.reign").exists() else "0"
        with running(cmd, cwd=ROOT, env=env) as client:
            until = time.monotonic() + 260
            while client.poll() is None:
                if time.monotonic() > until:
                    raise TimeoutError("Rift account smoke test")
                if (tmp / "request").is_file():
                    who, url, code = json.loads((tmp / "request").read_text())
                    (tmp / "request").unlink()
                    approve({"admin": admin, "member": member}[who], url, code)
                    approvals += 1
                lifecycle(tmp, admin, csrf, backups)
                if (tmp / "restart").is_file():
                    for action, label in [("stop", "已停用"), ("start", "运行中")]:
                        fields = e2e.Inputs(admin.call(HOME)).values
                        admin.call(HOME + "/action", dict(fields, action=action), 303)
                        wait_for(admin, lambda html, label=label: label in html)
                    (tmp / "restart").unlink()
                time.sleep(0.04)
            assert client.returncode == 0 and approvals == (1 if desktop else 2 if mobile else 6), (
                "Rift sync test did not complete"
            )
        if not desktop:
            audit_check(admin)
        databases = list(tmp.rglob("service.sqlite3*"))
        assert databases
        for path in databases:
            body = path.read_bytes()
            for raw in [
                b"owner-desk",
                b"guest-phone",
                b"server-1.invalid",
                b"only-on-source",
                b"synthetic-host",
                b"dev-group",
            ]:
                assert raw not in body
        print(
            "Desktop login, pair, sync and sign out OK"
            if desktop
            else "Mobile sync and revocation OK"
            if mobile
            else "Two accounts, three clients, pairing, encrypted library, revocation and restart OK"
        )


if __name__ == "__main__":
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="rift-reign-test-") as work:
        exercise(Path(work))
