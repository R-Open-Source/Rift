"""Build the self-contained rift executable, including all file protocols."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile

ROOT = Path(__file__).resolve().parents[1]
VERSION = re.search(r'(?m)^version = "([^"]+)"', (ROOT / "Cargo.toml").read_text()).group(1)
# Preserve macOS app identity across the rename.
BUNDLE_ID = "io.ayasukaran.rtermx.local"
APP_ICON = ROOT / "assets/rift-icon.png"
# The original updater accepted exactly six paths. The icon is the seventh.
MAC_UPDATE_FORMAT = 2
LICENSES = {
    "vt100.txt": ROOT / "vendor/vt100/LICENSE",
    "JetBrainsMono.txt": ROOT / "vendor/fonts/JetBrainsMono/OFL.txt",
    "FiraCode.txt": ROOT / "vendor/fonts/FiraCode/OFL.txt",
}


EDITIONS = ("offline", "online")


def license_bytes(name):
    data = LICENSES[name].read_bytes()
    # Earlier updaters accept only these exact archive paths. Keep both
    # font notices intact in the existing font license document.
    if name == "JetBrainsMono.txt":
        data += b"\n\nJetBrainsMono Nerd Font Mono 3.5.1\n\n"
        data += (ROOT / "vendor/fonts/JetBrainsMonoNerdFontMono/NERD-FONTS-LICENSE").read_bytes()
    return data


def install_licenses(folder):
    folder.mkdir(parents=True, exist_ok=True)
    for name in LICENSES:
        dest = folder / name
        temp = dest.with_name(f".{name}.{os.getpid()}.new")
        temp.write_bytes(license_bytes(name))
        temp.replace(dest)


def verify_version(build, edition):
    """Do not label an out-of-date executable with the workspace version."""
    binary = build / ("rift.exe" if sys.platform == "win32" else "rift")
    version = subprocess.check_output([str(binary), "--version"], text=True, timeout=20).strip()
    if version != f"Rift {VERSION}":
        raise RuntimeError(f"程序版本与 Cargo.toml 中的 {VERSION} 不一致，请重新构建")
    variant = subprocess.check_output([str(binary), "--edition"], text=True, timeout=20).strip()
    if variant != edition:
        raise RuntimeError(f"程序为 {variant}，不能用作 {edition} 安装包")


def install(binary, dest):
    dest.parent.mkdir(parents=True, exist_ok=True)
    temp = dest.with_name(f".{dest.name}.{os.getpid()}.new")
    shutil.copy2(binary, temp)
    temp.replace(dest)


def build_root_id(build):
    return hashlib.sha256(os.fsencode(build.resolve())).hexdigest()


def asset_name(edition="online"):
    if edition not in EDITIONS:
        raise ValueError("未知的发行版本")
    system = {"darwin": "macos", "linux": "linux", "win32": "windows"}[sys.platform]
    machine = platform.machine().lower()
    arch = {"amd64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
    prefix = "rift" if edition == "online" else "rift-offline"
    return f"{prefix}-{system}-{arch}.zip"


def update_asset(build, bundle=None, local_build=None, *, edition="online"):
    """Publish the archive first. A reader with stale metadata will reject it."""
    directory = build / (".rift-updates" if local_build else "updates")
    if directory.is_symlink():
        raise RuntimeError("更新包目录不能是符号链接")
    directory.mkdir(exist_ok=True)
    dest = directory / asset_name(edition)
    with tempfile.TemporaryDirectory(dir=directory) as temp:
        staged = Path(temp) / dest.name
        with zipfile.ZipFile(staged, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=5) as archive:
            if bundle:
                for source in sorted(bundle.rglob("*")):
                    if source.is_symlink():
                        raise RuntimeError("更新包中不允许符号链接")
                    if source.is_file():
                        archive.write(source, source.relative_to(bundle.parent))
            else:
                exe = "rift.exe" if sys.platform == "win32" else "rift"
                archive.write(build / exe, exe)
                for name in LICENSES:
                    archive.writestr(f"Licenses/{name}", license_bytes(name))
        manifest = Path(temp) / "manifest.json"
        digest = hashlib.sha256()
        with staged.open("rb") as stream:
            for block in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(block)
        data = dict(version=VERSION, asset=dest.name, size=staged.stat().st_size, sha256=digest.hexdigest())
        if local_build:
            data["build"] = local_build
        manifest.write_text(json.dumps(data), encoding="utf-8")
        staged.replace(dest)
        channel = "latest.json" if edition == "online" else "latest-offline.json"
        manifest.replace(directory / channel if local_build else dest.with_suffix(".json"))
    return dest


def mac_destination(build):
    # Replacing files inside a running signed .app can invalidate Keychain
    # access for the existing session.
    try:
        processes = subprocess.check_output(["/bin/ps", "-Aww", "-o", "comm="], text=True, errors="replace")
    except (OSError, subprocess.CalledProcessError):
        return Path(tempfile.mkdtemp(prefix="rift-next-", dir=build)) / "Rift.app"
    active = {Path(p).resolve() for p in processes.splitlines() if p.endswith("/Contents/MacOS/rift")}
    parent = build
    index = 1
    while True:
        dest = parent / "Rift.app"
        if (dest / "Contents/MacOS/rift").resolve() not in active:
            return dest
        if parent == build:
            info = plistlib.loads((dest / "Contents/Info.plist").read_bytes())
            if (info.get("RiftBuildRoot") == build_root_id(build)
                    and info.get("RiftUpdateFormat") == MAC_UPDATE_FORMAT):
                return None  # The running application can update in place.
        # Preserve a live bundle whose updater cannot accept this archive.
        parent = build / ("rift-next" if index == 1 else f"rift-next-{index}")
        index += 1


def package_mac(build, *, stage_update=False, release_asset=False, edition="online"):
    with tempfile.TemporaryDirectory(prefix=".rift-build-", dir=build) as temp:
        staged = Path(temp) / "Rift.app"
        app = staged / "Contents"
        install(build / "rift", app / "MacOS" / "rift")
        install_licenses(app / "Resources/Licenses")
        info = dict(
            CFBundleDisplayName="Rift", CFBundleExecutable="rift",
            CFBundleIdentifier=BUNDLE_ID, CFBundleName="Rift",
            CFBundlePackageType="APPL", CFBundleShortVersionString=VERSION,
            CFBundleVersion=VERSION, NSHighResolutionCapable=True,
        )
        install(APP_ICON, app / "Resources/rift-icon.png")
        info["CFBundleIconFile"] = "rift-icon.png"
        info["RiftUpdateFormat"] = MAC_UPDATE_FORMAT
        info["RiftEdition"] = edition
        dest = None if stage_update or release_asset else mac_destination(build)
        build_id = time.time_ns() // 1000
        if not release_asset:
            root = build if dest is None else dest.parent
            info.update(RiftBuildRoot=build_root_id(root), RiftBuild=build_id)
        (app / "Info.plist").write_bytes(plistlib.dumps(info))
        subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", "--timestamp=none",
                        str(staged)], check=True)
        subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict",
                        str(staged)], check=True)
        # Publish only complete, verified bundles. Never clear an arbitrary
        # directory just because it happens to be named Rift.app.
        if release_asset:
            return update_asset(build, staged, edition=edition)
        if dest is None:
            archive = update_asset(build, staged, build_id, edition=edition)
            print(f"本地更新已准备好，请在 Rift 设置中更新。{archive}", file=sys.stderr)
            return build / "Rift.app"
        dest.parent.mkdir(parents=True, exist_ok=True)
        previous = Path(temp) / "previous.app"
        if dest.exists():
            if mac_destination(build) != dest:
                raise RuntimeError("应用运行状态已变化，保留现有版本，请重新打包")
            info = plistlib.loads((dest / "Contents/Info.plist").read_bytes())
            if dest.is_symlink() or info.get("CFBundleIdentifier") != BUNDLE_ID:
                raise RuntimeError(f"无法替换非本项目构建的应用 {dest}")
            dest.rename(previous)
        try:
            staged.rename(dest)
        except OSError:
            if previous.exists():
                previous.rename(dest)
            raise
        return dest


def verify_archive(path):
    meta = json.loads(path.with_suffix(".json").read_bytes())
    if (meta["version"] != VERSION or meta["asset"] != path.name
            or meta["size"] != path.stat().st_size or meta["sha256"] != hashlib.sha256(path.read_bytes()).hexdigest()):
        raise ValueError(f"更新包与清单不一致 {path.name}")
    with zipfile.ZipFile(path) as archive:
        if archive.testzip() is not None:
            raise ValueError(f"更新包损坏 {path.name}")


def build(args, edition):
    if not args.skip_build:
        cmd = ["cargo", "build", "--locked", "-p", "rift-app", "--bin", "rift", "--no-default-features"]
        if edition == "online":
            cmd += ["--features", "online"]
        if args.release:
            cmd.append("--release")
        subprocess.run(cmd, cwd=ROOT, check=True)
    out = ROOT / os.environ.get("CARGO_TARGET_DIR", "target") / ("release" if args.release else "debug")
    verify_version(out, edition)
    if sys.platform == "darwin":
        dest = package_mac(out, stage_update=args.stage_update, release_asset=args.update_asset, edition=edition)
    elif args.update_asset:
        dest = update_asset(out, edition=edition)
    else:
        install_licenses(out / "Licenses")
        dest = out
    if args.update_asset:
        verify_archive(dest)
    print(edition, dest)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--edition", choices=(*EDITIONS, "both"), help="发布构建默认生成两版，本地构建默认 offline")
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--skip-build", action="store_true")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--stage-update", action="store_true", help="为本机 macOS 开发版生成应用内更新")
    modes.add_argument("--update-asset", action="store_true", help="生成可发布的独立更新包")
    args = parser.parse_args()
    if args.stage_update and sys.platform != "darwin":
        parser.error("--stage-update 仅用于 macOS 本地构建")
    if args.update_asset and not args.release:
        parser.error("发布更新包请同时使用 --release")
    selected = args.edition or ("both" if args.update_asset else "offline")
    if selected == "both" and (args.skip_build or not args.update_asset):
        parser.error("两版需要分别编译，请使用 --release --update-asset，或用 --edition 指定单版")
    for edition in (EDITIONS if selected == "both" else (selected,)):
        build(args, edition)
