"""Exercise the packaged, isolated Rift service using Reign's own test harness."""

import json
import os
import platform
import re
import secrets
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path
from urllib.parse import urlencode

ROOT = Path(__file__).resolve().parents[1]
SERVICE = ROOT / "server/reign"
REIGN = Path(os.environ.get("REIGN_SOURCE", ROOT.parent / "Reign")).resolve()
BIN = Path(os.environ.get("REIGN_BIN", REIGN / "target/debug")).resolve()
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
sys.dont_write_bytecode = True
sys.path.insert(0, str(REIGN / "tests"))
import e2e
import pg
import portal
from onboarding import LinkPage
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
    with pg.Lab() as lab, local_instance(tmp, pub, lab) as test:
        yield test


@contextmanager
def local_instance(tmp, pub, lab):
    port = free_port()
    origin = f"http://localhost:{port}"
    env = lab.env()
    portal.configure(env, port)
    (tmp / "plugins").mkdir()
    (tmp / "reign.toml").write_text(
        f'issuer = "{origin}"\nbind = "127.0.0.1:{port}"\n'
        'state_dir = "data"\nmodule_dir = "plugins"\n'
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
    address, trust = (
        subprocess.check_output(
            [host, "route-info", "--address", env["REIGN_ROUTE_BIND"]],
            cwd=tmp,
            env=env,
            text=True,
        )
        .strip()
        .splitlines()
    )
    pin = trust.removeprefix("SHA-256 ")
    assert address == "route://" + env["REIGN_ROUTE_BIND"] and re.fullmatch(
        r"[a-fA-F0-9]{64}", pin
    )
    profile = tmp / "test.portal"
    with profile.open("xb") as out:
        subprocess.run(
            [
                host,
                "portal-create",
                "rift-test",
                "--management",
                "--address",
                env["REIGN_ROUTE_BIND"],
            ],
            cwd=tmp,
            env=env,
            stdout=out,
            check=True,
        )
    with running([host, "serve"], cwd=tmp, env=env) as server:
        for _ in range(100):
            assert server.poll() is None
            if not subprocess.run(
                [host, "health"],
                cwd=tmp,
                env=env,
                check=False,
                capture_output=True,
                timeout=4,
            ).returncode:
                break
            time.sleep(0.1)
        else:
            raise TimeoutError("Reign readiness")
        cmd = [BIN / "reign-portal", "--profile", profile]
        tcp = os.getenv("RIFT_TEST_TCP") == "1"
        if tcp:
            cmd.append("--tcp")
        # The adapter is used by the test administrator only. The client
        # receives a Route address and an independent fingerprint, never the
        # admin URL or Portal profile.
        with admin_portal(
            cmd, tmp, env, origin, address, pin, password, lab
        ) as services:
            yield services


def admin_ready(adapter, origin, address):
    admin = e2e.Browser(origin)
    for _ in range(150):
        assert adapter.poll() is None
        try:
            info = admin.call("/.well-known/oauth-authorization-server")
            assert (
                info["issuer"] == origin
                and "route://" + info["route_dial_address"] == address
            )
            return admin
        except ConnectionError:
            time.sleep(0.1)
    raise TimeoutError("Reign admin Portal readiness")


@contextmanager
def admin_portal(cmd, tmp, env, origin, address, pin, password, lab):
    adapter = None

    def start():
        nonlocal adapter
        adapter = subprocess.Popen(cmd, cwd=tmp, env=env)
        return admin_ready(adapter, origin, address)

    def stop():
        if adapter and adapter.poll() is None:
            adapter.terminate()
            adapter.wait(timeout=15)

    def native_only(test_env):
        stop()
        try:
            subprocess.run(
                [
                    "cargo",
                    "test",
                    "--locked",
                    "-p",
                    "rift-account",
                    "--features",
                    "client",
                    "--lib",
                    "client::integration::native_without_portal",
                    "--",
                    "--ignored",
                    "--nocapture",
                ],
                check=True,
                env=test_env,
                cwd=ROOT,
                timeout=300,
            )
        finally:
            start()

    try:
        admin = start()
        yield (
            admin,
            admin.login("admin", password),
            address,
            pin,
            password,
            lab,
            native_only,
        )
    finally:
        stop()


def issue_links(admin, csrf, address, public):
    """Issue fresh server and recipient-specific codes using Reign's real admin UI."""
    assert re.fullmatch(r"[A-Za-z0-9_-]{43}", public)
    page = "/admin/connect"
    fields = e2e.Inputs(admin.call(page)).values
    admin.call(page, dict(csrf=csrf, revision=fields["revision"], public=address, lan=""), 303)
    direct = LinkPage(admin.call(page))
    assert direct.link("server-link").startswith(address + "#sha256=")
    revision = e2e.Inputs(admin.call(page)).values["revision"]

    def issue():
        data = dict(csrf=csrf, revision=revision, network="public", device_public=public, days=1)
        result = LinkPage(admin.call(page + "/invite", data, 200))
        assert address not in result.link("device-link")
        return result

    return direct, issue(), issue()


def lifecycle(work, admin, csrf, backups):
    for action in [
        "upgrade",
        "rollback",
        "failed",
        "readonly",
        "writable",
        "backup",
        "restore",
    ]:
        flag = work / action
        if not flag.is_file():
            continue
        if action in ("upgrade", "failed"):
            version = "998.0.0" if action == "upgrade" else "999.0.0"
            ticket = import_file(
                admin, csrf, (work / (version + ".reign")).read_bytes()
            )
            form = e2e.Inputs(admin.call(f"{HOME}?preview={ticket}")).values
            admin.call(HOME + "/action", dict(form, action="install"), 303)
            expected = version if action == "upgrade" else "已恢复原版本"
            wait_for(
                admin,
                lambda page, expected=expected: expected in page and "运行中" in page,
            )
        elif action == "rollback":
            form = e2e.Inputs(admin.call(HOME)).values
            admin.call(HOME + "/action", dict(form, action=action), 303)
            wait_for(admin, lambda page: "运行中" in page and "回滚" in page)
        else:
            page = admin.call("/admin/data?service=rift")
            assert "PostgreSQL · 结构 1" in page
            values = e2e.Inputs(page).values
            form = {k: values[k] for k in ("csrf", "service", "generation")}
            if action in ("readonly", "writable"):
                admin.call(
                    "/admin/data/config", {**form, "value.read_only": "bad"}, 400
                )
                admin.call(
                    "/admin/data/config",
                    {**form, "value.read_only": str(action == "readonly").lower()},
                    303,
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


# Synthetic values shared with the Rust fixtures. Do not print a
# database dump, an authentication payload or the dumped log body on error.
CREDENTIAL_MARKERS = (
    "fixture-login-password", "fixture-access-id", "fixture-storage-secret",
    "fixture-session-token", "fixture-mobile-login", "fixture-mobile-replaced",
    "fixture-desktop-password", "fixture-key-passphrase", "PRIVATE KEY-----",
    "shared-credentials",
)


def audit_check(admin):
    events = exported(admin, "/admin/audit/download?service=rift")
    writes = [
        e for e in events if e["source"] == "service" and e["result"] == "success"
    ]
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
        *CREDENTIAL_MARKERS,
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
    with instance(tmp, public) as (
        admin,
        csrf,
        address,
        pin,
        password,
        lab,
        native_only,
    ):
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
        for user, value in (("member", secret), ("admin", password)):
            with os.fdopen(
                os.open(
                    tmp / (user + ".secret"),
                    os.O_CREAT | os.O_EXCL | os.O_WRONLY,
                    0o600,
                ),
                "w",
            ) as handle:
                handle.write(value)
        env = dict(
            os.environ,
            RIFT_TEST_DATA=str(tmp),
            RIFT_TEST_REIGN=address,
            RIFT_TEST_PIN=pin,
        )
        if not (desktop or mobile):
            native_only(env)
            print(
                "Native pin, consent, account-only, refresh and revocation without Portal OK",
                flush=True,
            )
        backups = []
        env["RIFT_TEST_LIFECYCLE"] = "1" if (tmp / "998.0.0.reign").exists() else "0"
        with running(cmd, cwd=ROOT, env=env) as client:
            until = time.monotonic() + 300
            while client.poll() is None:
                if time.monotonic() > until:
                    raise TimeoutError("Rift account smoke test")
                flag = tmp / "issue-fixture"
                if flag.is_file():
                    direct, first, second = issue_links(
                        admin, csrf, address, (tmp / "recipient").read_text()
                    )
                    (tmp / "universal").write_text(direct.link("server-link"))
                    (tmp / "device-a").write_text(first.link("device-link"))
                    (tmp / "device-b").write_text(second.link("device-link"))
                    flag.unlink()
                lifecycle(tmp, admin, csrf, backups)
                if (tmp / "restart").is_file():
                    for action, label in [("stop", "已停用"), ("start", "运行中")]:
                        fields = e2e.Inputs(admin.call(HOME)).values
                        admin.call(HOME + "/action", dict(fields, action=action), 303)
                        wait_for(admin, lambda html, label=label: label in html)
                    (tmp / "restart").unlink()
                time.sleep(0.04)
            assert client.returncode == 0, "Rift sync test did not complete"
        if not desktop:
            audit_check(admin)
        # Check managed databases, including any retained generations. No
        # account secrets or connection strings are printed by this probe.
        dbs = lab.query(
            "SELECT name FROM service_databases WHERE service_id='rift'"
        ).splitlines()
        assert dbs
        for name in dbs:
            assert re.fullmatch(r"rg_[0-9a-f]{40}", name)
            body = lab.query(
                "SELECT row_to_json(s)::text FROM spaces s UNION ALL SELECT row_to_json(d)::text FROM devices d "
                "UNION ALL SELECT row_to_json(r)::text FROM receipts r UNION ALL SELECT row_to_json(i)::text FROM invitations i",
                name,
            )
            for raw in (
                *CREDENTIAL_MARKERS,
                "owner-desk",
                "guest-phone",
                "server-1.invalid",
                "only-on-source",
                "synthetic-host",
                "dev-group",
            ):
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
