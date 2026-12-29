"""Build Finder installers from the exact signed bundles used by the updater."""

import argparse
import ctypes
import os
import platform
import plistlib
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

from tools import bundle

POSITIONS = {"Rift.app": (146, 112), "Applications": (494, 112)}


def check_app(app, edition, arch):
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    expected = {
        "CFBundleIdentifier": bundle.BUNDLE_ID,
        "CFBundleExecutable": "rift",
        "CFBundleVersion": bundle.VERSION,
        "CFBundleShortVersionString": bundle.VERSION,
        "RiftEdition": edition,
    }
    if any(info.get(k) != v for k, v in expected.items()) or "RiftBuildRoot" in info:
        raise ValueError("应用身份或版本不匹配")
    subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)
    binary = app / "Contents/MacOS/rift"
    if subprocess.check_output(["lipo", "-archs", binary], text=True).strip() != arch:
        raise ValueError("应用架构不匹配")
    if platform.machine() == arch:
        bundle.verify_version(binary.parent, edition)


def extract(archive, directory):
    bundle.verify_archive(archive)
    files = [
        "MacOS/rift",
        "Info.plist",
        "Resources/rift-icon.png",
        "_CodeSignature/CodeResources",
        *(f"Resources/Licenses/{name}" for name in bundle.LICENSES),
    ]
    members = [f"Rift.app/Contents/{name}" for name in files]
    with zipfile.ZipFile(archive) as z:
        if sorted(z.namelist()) != sorted(members):
            raise ValueError("安装包内容与更新器约定不一致")
        for name in members:
            z.extract(name, directory)
    (directory / members[0]).chmod(0o755)
    return directory / "Rift.app"


def verify_replacement(app, work, edition, arch, previous):
    dest = work / "Applications/Rift.app"
    dest.parent.mkdir()
    if previous:
        info = plistlib.loads((previous / "Contents/Info.plist").read_bytes())
        if info.get("CFBundleIdentifier") != bundle.BUNDLE_ID:
            raise ValueError("旧版应用标识不匹配")
        subprocess.run(["ditto", previous, dest], check=True)
    else:
        (dest / "Contents").mkdir(parents=True)
        (dest / "Contents/Info.plist").write_bytes(plistlib.dumps({"CFBundleIdentifier": bundle.BUNDLE_ID}))
    marker = dest / "Contents/old-version"
    marker.write_text("old")
    new = work / "staged.app"
    subprocess.run(["ditto", app, new], check=True)
    swap = ctypes.CDLL(None, use_errno=True).renamex_np
    # Atomic exchange only inside this test's isolated Applications directory.
    if swap(os.fsencode(new), os.fsencode(dest), 2) != 0:
        raise OSError(ctypes.get_errno(), "模拟更新失败")
    if marker.exists() or (new / "Contents/old-version").read_text() != "old":
        raise ValueError("覆盖安装留下旧文件")
    check_app(dest, edition, arch)


def verify_image(image, archive, edition, arch, previous=None):
    from ds_store import DSStore

    subprocess.run(["hdiutil", "verify", image], stdout=subprocess.DEVNULL, check=True)
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        disk = work / "disk"
        disk.mkdir()
        subprocess.run(
            ["hdiutil", "attach", "-readonly", "-noautoopen", "-nobrowse", "-mountpoint", disk, image],
            stdout=subprocess.DEVNULL,
            check=True,
        )
        try:
            if os.readlink(disk / "Applications") != "/Applications":
                raise ValueError("应用程序目录快捷方式错误")
            with DSStore.open(str(disk / ".DS_Store"), "r") as ds:
                for name, pos in POSITIONS.items():
                    if tuple(ds[name]["Iloc"]) != pos:
                        raise ValueError("Finder 图标位置错误")
            app = disk / "Rift.app"
            check_app(app, edition, arch)
            with zipfile.ZipFile(archive) as z:
                for name in z.namelist():
                    if (disk / name).read_bytes() != z.read(name):
                        raise ValueError("磁盘映像与应用内更新包不一致")
            verify_replacement(app, work, edition, arch, previous)
        finally:
            subprocess.run(["hdiutil", "detach", disk], check=True)


def create(out, edition, previous=None):
    import dmgbuild

    arch = platform.machine()
    archive = out / bundle.asset_name(edition)
    label = f"Rift {bundle.VERSION} {edition.title()}"
    name = f"Rift-{bundle.VERSION}-{edition.title()}-macOS-{arch}.dmg"
    with tempfile.TemporaryDirectory(dir=out) as temp:
        folder = Path(temp)
        app = extract(archive, folder)
        check_app(app, edition, arch)
        image = folder / name
        dmgbuild.build_dmg(
            str(image),
            label,
            settings={
                "format": "UDZO",
                "filesystem": "HFS+",
                "files": [str(app)],
                "symlinks": {"Applications": "/Applications"},
                "icon_locations": POSITIONS,
                "icon_size": 104,
                "text_size": 14,
                "show_icon_preview": True,
                "window_rect": ((160, 155), (640, 240)),
                "background": "builtin-arrow",
            },
        )
        verify_image(image, archive, edition, arch, previous)
        image.replace(out / name)
    return out / name


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--edition", choices=bundle.EDITIONS)
    parser.add_argument("--previous", type=Path, help="用旧版 Rift.app 的副本验证覆盖安装")
    args = parser.parse_args()
    if sys.platform != "darwin":
        parser.error("请使用 macOS 构建机")
    output = bundle.ROOT / os.environ.get("CARGO_TARGET_DIR", "target") / "release/updates"
    for variant in (args.edition,) if args.edition else bundle.EDITIONS:
        print(create(output, variant, args.previous))
