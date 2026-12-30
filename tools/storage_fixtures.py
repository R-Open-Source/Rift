"""Loopback-only fixtures for storage_loopback.rs. Every share, key and login is temporary."""
import asyncio
import json
import logging
import os
from pathlib import Path
import secrets
import shlex
import socket
import struct
import sys
import tempfile
import threading
import time

import asyncssh
import boto3
import spnego
from impacket import smbserver, smb3structs as smb2
from moto.server import ThreadedMotoServer

LOCAL = "127.0.0.1"
PASSWORD = secrets.token_hex(18)
LOGIN = "fixture"
CLIENT = asyncssh.generate_private_key("ssh-ed25519")
USER_CA = asyncssh.generate_private_key("ssh-ed25519")


class Files(asyncssh.SFTPServer):
    def exit(self):
        # OpenSSH scp requires a successful SSH channel status in addition to SFTP EOF.
        self.channel.exit(0)


class Server(asyncssh.SSHServer):
    def __init__(self, root, echo_port, remote_port, peers):
        self.peers = peers
        self.root = root
        self.echo_port = echo_port
        self.remote_port = remote_port
        self.authenticated = False

    def auth_completed(self):
        self.authenticated = True
        with (self.root.parent / f"{self.root.name}.logins").open("a") as log:
            log.write("login\n")

    def connection_lost(self, exc):
        if self.authenticated:
            with (self.root.parent / f"{self.root.name}.disconnects").open("a") as log:
                log.write("disconnect\n")

    def connection_requested(self, dest_host, dest_port, orig_host, orig_port):
        if dest_host != LOCAL:
            return False
        # Only the next disposable server can be reached through this hop.
        next_server = {"a": 1, "b": 2}.get(self.root.name)
        if next_server is not None and dest_port == self.peers[next_server].get_port():
            (self.root.parent / f"{self.root.name}.jumped").write_text(str(dest_port))
            return True
        return dest_port == self.echo_port

    def server_requested(self, listen_host, listen_port):
        return listen_host == LOCAL and listen_port == self.remote_port

    def password_auth_supported(self):
        return not (self.root.parent / f"{self.root.name}.key-only").exists()

    def validate_password(self, username, password):
        return username == LOGIN and password == PASSWORD

    def public_key_auth_supported(self):
        return not (self.root.parent / f"{self.root.name}.password-only").exists()

    def kbdint_auth_supported(self):
        if (self.root.parent / f"{self.root.name}.interactive").exists():
            return True
        return super().kbdint_auth_supported()

    def get_kbdint_challenge(self, username, lang, submethods):
        return ("Fixture", "", "", [("Verification code", False)])

    def validate_kbdint_response(self, username, responses):
        return username == LOGIN and list(responses) == ["fixture-code"]

    def validate_ca_key(self, username, key):
        return username == "certuser" and key == USER_CA.convert_to_public()

    def validate_public_key(self, username, key):
        protected = self.root.parent / "identity-protected.pub"
        if self.root.name == "c" and protected.exists():
            return username == LOGIN and key == asyncssh.read_public_key(protected)
        fixture_key = self.root.parent / "fixture key.pub"
        if self.root.name == "b" and fixture_key.exists():
            return username == LOGIN and key == asyncssh.read_public_key(fixture_key)
        return username == LOGIN and key == CLIENT.convert_to_public()


def authenticate(conn_id, server, packet):
    # The stock test server omits the final SPNEGO integrity token required by
    # the Rust SMB client. Delegate the whole exchange to the standard acceptor.
    state = server.getConnectionData(conn_id, checkStatus=False)
    if "acceptor" not in state:
        state["acceptor"] = spnego.server(protocol="negotiate", service="cifs")
        state["Uid"] = secrets.randbelow(65534) + 1
    ctx = state["acceptor"]
    request = smb2.SMB2SessionSetup(packet["Data"])
    state["Capabilities"] = request["Capabilities"]
    token = ctx.step(request["Buffer"]) or b""
    response = smb2.SMB2SessionSetup_Response()
    response["SecurityBufferOffset"] = 72
    response["SecurityBufferLength"] = len(token)
    response["Buffer"] = token
    status = smbserver.STATUS_MORE_PROCESSING_REQUIRED
    if ctx.complete:
        state.update(Authenticated=True, user_name=LOGIN, user_domain_name="",
                     SignatureEnabled=True, SigningSessionKey=ctx.session_key, SignSequenceNumber=1)
        status = smbserver.STATUS_SUCCESS
    server.setConnectionData(conn_id, state)
    return [response], None, status


def file_controls(conn_id, server, packet):
    # Empty input still points at the buffer in a successful SMB2 IOCTL reply.
    responses, packets, status = smbserver.SMB2Commands.smb2Ioctl(conn_id, server, packet)
    if status == smbserver.STATUS_SUCCESS:
        responses[0]["InputOffset"] = responses[0]["OutputOffset"]
    return responses, packets, status


def checked_fsctl(handler):
    def handle(conn_id, server, request):
        try:
            return handler(conn_id, server, request)
        except Exception as exc:
            print(f"Fixture {handler.__name__} failed: {exc!r}",file=sys.stderr,flush=True)
            return smb2.SMB2Error(), smbserver.STATUS_INVALID_PARAMETER
    return handle


@checked_fsctl
def resume_key(conn_id, server, request):
    # The stock fixture has no offload operations. Advertise them for our two
    # known fixture files, and explicitly reject other files to exercise relay.
    state = server.getConnectionData(conn_id)
    handle = request["FileID"].getData()
    item = state["OpenedFiles"][handle]
    if Path(item["FileName"]).name == "slow.txt":
        # Only the optional offload connection stalls. Ordinary reads stay usable.
        time.sleep(6)
    if Path(item["FileName"]).name not in ("hello 中文.txt", "large.bin"):
        return smb2.SMB2Error(), smbserver.STATUS_INVALID_DEVICE_REQUEST
    key = secrets.token_bytes(24)
    state.setdefault("copy_keys", {})[key] = handle
    return key + bytes(4), smbserver.STATUS_SUCCESS


@checked_fsctl
def copy_chunk(conn_id, server, request):
    state = server.getConnectionData(conn_id)
    data = request["Buffer"]
    key, count = struct.unpack_from("<24sI", data)
    if count > 16 or len(data) != 32 + count * 24:
        return smb2.SMB2Error(), smbserver.STATUS_INVALID_PARAMETER
    source = state["OpenedFiles"][state["copy_keys"][key]]
    target = state["OpenedFiles"][request["FileID"].getData()]
    if not Path(target["FileName"]).name.startswith(".rift-"):
        return smb2.SMB2Error(), smbserver.STATUS_INVALID_PARAMETER
    written = 0
    for i in range(count):
        src, dst, length = struct.unpack_from("<QQI", data, 32 + 24 * i)
        if length > 1024 * 1024 or src != dst or dst > 18 * 1024 * 1024:
            return smb2.SMB2Error(), smbserver.STATUS_INVALID_PARAMETER
        buf = os.pread(source["FileHandle"], length, src)
        written += os.pwrite(target["FileHandle"], buf, dst)
    return struct.pack("<III", count, 0, written), smbserver.STATUS_SUCCESS


async def run(base):
    logging.getLogger("werkzeug").setLevel(logging.ERROR)
    key = base / "identity"
    key.write_bytes(CLIENT.export_private_key())
    key.chmod(0o600)
    # This user accepts only a CA-signed certificate. The raw key and
    # password can never authenticate as certuser.
    cert = USER_CA.generate_user_certificate(CLIENT, "test-user", principals=["certuser"])
    (base / "user-cert.pub").write_bytes(cert.export_certificate())
    (base / "user.pub").write_bytes(CLIENT.export_public_key())
    ssh = []

    async def echo(reader, writer):
        try:
            while data := await reader.read(1024):
                writer.write(data)
                await writer.drain()
        finally:
            writer.close()
            await writer.wait_closed()

    echo_server = await asyncio.start_server(echo, LOCAL, 0)
    echo_port = echo_server.sockets[0].getsockname()[1]
    with socket.socket() as reserved:
        reserved.bind((LOCAL, 0))
        remote_port = reserved.getsockname()[1]
    (base / "test-ports").write_text(f"{echo_port} {remote_port}")

    async def server(name, offload):
        root = base / name
        root.mkdir()
        (root / "src").mkdir()
        (root / "dst").mkdir()
        (root / "src/hello 中文.txt").write_bytes(b"direct file\n")
        if os.environ.get("RIFT_FIXTURE_EXAMPLES") == "1":
            for folder in ("src", "dst"):
                for sub in ("backups", "config", "data", "logs", "releases", "scripts", ".cache"):
                    (root / folder / sub).mkdir()
                for filename, content in [("README.md", "# " + name), ("服务清单.csv", "name,port\napi,8080\n"),
                                          ("server.toml", 'region = "local"\n'), ("deploy.sh","#!/bin/sh\n")]:
                    (root / folder / filename).write_text(content)

            import tarfile
            with tarfile.open(root / "src/build-1.14.tar.gz", "w:gz") as package:
                for filename in ("README.md", "deploy.sh", "server.toml"):
                    package.add(root / "src" / filename, arcname=filename)

        async def command(process):
            if (process.command or "").startswith("/bin/sh -c '# rift-host-info-v2\n"):
                # Emulate a single OS + hardware identification, never run client shell code.
                with (base / f"{name}.os-checks").open("a") as log:
                    log.write("os\n")
                release = base / f"{name}.os-release"
                if release.is_file():
                    process.stdout.write("Linux\n" + release.read_text())
                else:
                    process.stdout.write("Linux\nID=ubuntu\nID_LIKE=debian\n" if name == "a" else "Darwin\n")
                process.stdout.write("rift-ready\n")
                if await process.stdin.readline() != "info\n":
                    process.exit(1)
                    return
                with (base / f"{name}.hardware-checks").open("a") as log:
                    log.write("once\n")
                process.stdout.write("rift-ack\nrift-hardware\n")
                if name == "a":
                    total = base / "a.mem-total-kib"
                    ram = f"ram-total-kib {int(total.read_text())}" if total.is_file() else "ram 1236950581248"
                    process.stdout.write("cpu AMD EPYC 7763 64-Core Processor\ncpu-cores 64\ncpu-sockets 1\ncpu-threads 128\ngpu NVIDIA GeForce RTX 4090\n"
                                         f"gpu NVIDIA GeForce RTX 4090\n{ram}\nram-type DDR4\n"
                                         "drives 2 0 0\ndrive-bytes 2000000000000 0 0 0\ndrive ssd 1 1000000000000\ndrive ssd 1 1000000000000\narray raid1 2\n")
                elif name == "b" and release.is_file():
                    process.stdout.write("cpu AMD Ryzen 9 9950X 16-Core Processor\ncpu-cores 4\ncpu-sockets 1\ncpu-threads 8\ngpu Device 1234:1111\n"
                                         "ram 17179869184\ndrives 0 0 1\ndrive-bytes 0 0 300000000000 0\n")
                else:
                    process.stdout.write("cpu Apple M4 Pro\ncpu-cores 14\ngpu Apple M4 Pro\ngpu-cores 20\n"
                                         "ram 51539607552\nram-type LPDDR5X\ndrives 1 0 0\ndrive-bytes 1000000000000 0 0 0\n")
                process.stdout.write("rift-end\n")
                process.exit(0)
                return
            if process.command is None:
                with (base / f"{name}.shells").open("a") as log:
                    log.write("shell\n")
                recording = base / f"{name}.mouse-input"
                if recording.is_file():
                    # Emulate a raw TUI followed by a shell. Only test bytes
                    # are recorded and no input is evaluated or executed.
                    process.channel.set_echo(False)
                    process.channel.set_line_mode(False)
                    process.stdout.write("\x1b[?1049h\x1b[?1002h\x1b[?1015h\x1b[?1006hREADY")
                    with recording.open("ab", buffering=0) as sink, (base / f"{name}.sizes").open("w") as sizes:
                        print(*process.term_size[:2], file=sizes, flush=True)
                        while True:
                            try:
                                chunk = await process.stdin.read(4096)
                            except asyncssh.TerminalSizeChanged as resize:
                                print(*resize.term_size[:2], file=sizes, flush=True)
                                continue
                            if not chunk:
                                break
                            sink.write(chunk.encode())
                            if "q" in chunk:
                                process.stdout.write("\x1b[?1006l\x1b[?1015l\x1b[?1002l\x1b[?1049lshell ready")
                    process.exit(0)
                    return
                process.stdout.write("SSH 测试会话已就绪\n")
                while True:
                    try:
                        line = await process.stdin.readline()
                        if not line or line.strip() == "exit":
                            break
                        if line.strip() == "ll-demo" and os.environ.get("RIFT_FIXTURE_EXAMPLES") == "1":
                            process.stdout.write("\x1b[2J\x1b[H\x1b]7;file://fixture/src\x07"
                                "\x1b[36mfixture@build\x1b[0m  \x1b[35m/src\x1b[0m  $ ll\n")
                            for path in sorted((root / "src").iterdir(), key=lambda f: (not f.is_dir(), f.name)):
                                mode = "drwxr-xr-x" if path.is_dir() else "-rw-r--r--"
                                color = 34 if path.is_dir() else 31 if path.name.endswith(".tar.gz") else 32
                                process.stdout.write(f"\x1b[36m{mode}\x1b[0m  1  fixture  staff  {path.stat().st_size:>5}  "
                                    f"\x1b[90mDec 16 18:14\x1b[0m  \x1b[1;{color}m{path.name}\x1b[0m\n")
                            process.stdout.write("\x1b[36mfixture@build\x1b[0m  \x1b[35m/src\x1b[0m  $ ")
                        if line.strip() in {"ls", "ll-zh"}:
                            (root / "src/release").mkdir(exist_ok=True)
                            (root / "src/release/build.txt").write_bytes(b"nested SSH file\n")
                            process.stdout.write("\x1b[2J\x1b[H\x1b]7;file://fixture/src\x07")
                            if line.strip() == "ll-zh":
                                process.stdout.write("\x1b[35m\uf432\x1b[0m ll\n总计 12K\n"
                                    "drwxrwxr-x+ 1 fixture staff 4.0K 12月28日 10:55 \x1b[34mrelease\x1b[0m\n"
                                    "-rw-rw-r--+ 1 fixture staff 12 2026年 6月 1日 \x1b[32mhello 中文.txt\x1b[0m\n"
                                    "\x1b[35m◈\x1b[0m \x1b[?2004h")
                            else:
                                process.stdout.write("fixture@build:/src$ ls\n"
                                    "\x1b[36mrelease\x1b[0m   'hello 中文.txt'\nfixture@build:/src$ ")
                        if line.strip() in {"ll", "ll-no-osc"}:
                            cwd = "\x1b]7;file://fixture/src\x07" if line.strip() == "ll" else ""
                            process.stdout.write("\x1b[2J\x1b[H" + cwd +
                                "\x1b[36mfixture\x1b[0m  \x1b[35m/src\x1b[0m  $ ll\n"
                                "total 12\n"
                                "-rw-r--r-- 1 fixture staff 12 Dec 16 18:14 \x1b[31mhello 中文.txt\x1b[0m\n")
                        if line.strip() == "rift-capture":
                            process.stdout.write("\x1b[32mSSH_IO_OK\x1b[0m\n")
                    except asyncssh.TerminalSizeChanged:
                        # Resize is a notification to a shell, not end-of-input.
                        continue
                with (base / f"{name}.shell_exits").open("a") as log:
                    log.write("exit\n")
                process.exit(0)
                return
            # Never provide a shell. Parse the built-in client's fixed scp invocation and run only a
            # bounded loopback copy, with a test-only identity belonging to this fixture.
            try:
                if not offload:
                    process.exit(1)
                    return
                lines = (process.command or "").splitlines()
                known = shlex.split(next(x for x in lines if x.startswith("printf " )))[2]
                argv = shlex.split(next(x for x in lines if x.startswith("scp ")))
                port = int(argv[argv.index("-P") + 1])
                if port not in [svc.get_port() for svc in ssh]:
                    raise ValueError("unknown fixture port")
                src, dst = argv[argv.index("--")+1:argv.index("--")+3]
                remote = f"{LOGIN}@{LOCAL}:"
                if src in ("/src/hello 中文.txt", "/src/move-direct.txt") and dst.startswith(remote + "/dst/.rift-"):
                    src = str(root / src[1:])
                elif src == remote + "/src/hello 中文.txt" and dst.startswith("/dst/.rift-"):
                    dst = str(root / dst[1:])
                else:
                    raise ValueError("invalid fixture copy")
                if "/" in dst.rsplit("/dst/", 1)[1] or not dst.endswith(".part"):
                    raise ValueError("invalid staging path")
                pins = base / "pins"
                pins.write_text(known + "\n")
                proc = await asyncio.create_subprocess_exec(
                    "scp", "-s", "-B", "-F", "/dev/null", "-i", str(key),
                    "-o", "IdentityAgent=none", "-o", "StrictHostKeyChecking=yes",
                    "-o", "HostKeyAlias=rift-peer", "-o", f"UserKnownHostsFile={pins}",
                    "-o", "GlobalKnownHostsFile=/dev/null", "-P", str(port), "--",
                    src, dst, stdin=asyncio.subprocess.DEVNULL,
                )
                process.exit(await proc.wait())
            except Exception as exc:
                print(f"Fixture rejected scp request: {exc!r}", file=sys.stderr)
                process.exit(1)

        host_key = asyncssh.generate_private_key("ssh-ed25519")
        ssh.append(await asyncssh.create_server(
            lambda: Server(root, echo_port, remote_port, ssh), LOCAL, 0, server_host_keys=[host_key],
            sftp_factory=lambda chan: Files(chan, chroot=str(root)),
            process_factory=command,
        ))
        with (base / "pretrusted").open("ab") as pins:
            pins.write(f"[{LOCAL}]:{ssh[-1].get_port()} ".encode() + host_key.export_public_key())

    for name in ("a", "b", "c"):
        await server(name, name == "a")

    folder = base / "share"
    folder.mkdir()
    smb = smbserver.SimpleSMBServer(listenAddress=LOCAL, listenPort=0)
    smb.getServer().daemon_threads = True
    smb.getServer().block_on_close = False
    smb.setSMB2Support(True)
    smb.addShare("demo", str(folder))
    credentials = base / "test-login"
    credentials.write_text(f":{LOGIN}:{PASSWORD}\n")
    os.environ["NTLM_USER_FILE"] = str(credentials)
    smb.getServer().hookSmb2Command(smb2.SMB2_SESSION_SETUP, authenticate)
    smb.getServer().hookSmb2Command(smb2.SMB2_IOCTL, file_controls)
    controls = smb.getServer().getIoctls()
    controls[smb2.FSCTL_SRV_REQUEST_RESUME_KEY] = resume_key
    controls[smb2.FSCTL_SRV_COPYCHUNK] = copy_chunk
    threading.Thread(target=smb.start, daemon=True).start()
    s3 = ThreadedMotoServer(ip_address=LOCAL, port=0, verbose=False)
    s3.start()
    url = f"http://{LOCAL}:{s3.get_host_and_port()[1]}"
    aws = boto3.client("s3", region_name="us-east-1", endpoint_url=url,
                       aws_access_key_id="fixture", aws_secret_access_key=PASSWORD)
    for bucket in ("demo-one", "demo-two"):
        aws.create_bucket(Bucket=bucket)
    if os.environ.get("RIFT_FIXTURE_EXAMPLES") == "1":
        for object_key in ("builds/latest.json", "logs/deploy.log", "releases/2026-12/manifest.json",
                           "report-2026-12.csv", "工作记录.md", "build-1.12.tar.gz", "服务配置.json",
                           "build-1.13.tar.gz", "checksums.txt", "dashboard.png"):
            aws.put_object(Bucket="demo-one", Key=object_key, Body=b"demo\n" * (len(object_key) * 180))
    print(json.dumps(dict(ports=[svc.get_port() for svc in ssh], password=PASSWORD,
                          smb=smb.getServer().server_address[1], endpoint=url,
                          base=str(base))), flush=True)
    await asyncio.to_thread(sys.stdin.readline)
    for svc in ssh:
        svc.close()
        await svc.wait_closed()
    echo_server.close()
    await echo_server.wait_closed()
    s3.stop()
    smb.getServer().shutdown()
    smb.stop()


if __name__ == "__main__":
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="rift-fixtures-") as directory:
        asyncio.run(run(Path(directory)))
