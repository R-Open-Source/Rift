"""Create a per-user Windows installer from Rift's verified portable update."""
import argparse
import codecs
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from urllib.request import urlopen
import zipfile

from tools import bundle


# Some Inno Setup 6 installations omit the simplified Chinese translation.
# Pin it to the upstream 6.7.1 source so builds do not depend on runner locales.
LANGUAGE_URL = (
    "https://raw.githubusercontent.com/jrsoftware/issrc/"
    "cfdf48923178df4b4f040e038b423aa555a61ffc/Files/Languages/Unofficial/ChineseSimplified.isl"
)
LANGUAGE_SHA256 = "7d544b9bb1d142cfa11f2e5d3cc8abe2e55f8e066c5124e3772675aa236e1278"


def stage_language(stage):
    with urlopen(LANGUAGE_URL, timeout=30) as response:
        data = response.read(128 * 1024)
    if hashlib.sha256(data).hexdigest() != LANGUAGE_SHA256:
        raise ValueError("Inno Setup 简体中文语言文件校验失败")
    # Older Inno Setup compilers use the system code page for BOM-less files.
    (stage / "ChineseSimplified.isl").write_bytes(codecs.BOM_UTF8 + data)


def unpack(archive, payload):
    """Only the four updater files can enter the payload from the archive."""
    meta = json.loads(archive.with_suffix(".json").read_bytes())
    if (meta["asset"] != archive.name or archive.name != "rift-windows-x86_64.zip"
            or meta["version"] != bundle.VERSION or meta["size"] != archive.stat().st_size
            or meta["sha256"] != hashlib.sha256(archive.read_bytes()).hexdigest()):
        raise ValueError("Windows 更新包与清单不一致")
    files = ["rift.exe", *("Licenses/" + name for name in bundle.LICENSES)]
    with zipfile.ZipFile(archive) as z:
        if sorted(z.namelist()) != sorted(files):
            raise ValueError("Windows 更新包文件列表不正确")
        for name in files:
            z.extract(name, payload)

    with (payload / "rift.exe").open("rb") as exe:
        header = exe.read(64)
        if not header.startswith(b"MZ") or len(header) != 64:
            raise ValueError("缺少 Windows 程序")
        exe.seek(struct.unpack_from("<I", header, 60)[0])
        pe = exe.read(94)
        # AMD64, PE32+, IMAGE_SUBSYSTEM_WINDOWS_GUI (no extra console window).
        if (pe[:6] != b"PE\0\0\x64\x86" or pe[24:26] != b"\x0b\x02"
                or pe[92:94] != b"\x02\x00"):
            raise ValueError("需要 Windows x64 图形界面程序")


def compiler():
    found = shutil.which("ISCC.exe")
    if found:
        return found
    for program_files in ("ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"):
        if root := os.getenv(program_files):
            for base in (Path(root), Path(root) / "Programs"):
                path = base / "Inno Setup 6/ISCC.exe"
                if path.is_file():
                    return str(path)
    raise RuntimeError("请安装 Inno Setup 6.5 或更新版本")


def compile_setup(archive):
    if not re.fullmatch(r"\d+\.\d+\.\d+", bundle.VERSION):
        raise ValueError("Windows 安装包需要三段式版本号")
    output = archive.parent / f"Rift-Setup-{bundle.VERSION}-x64.exe"
    with tempfile.TemporaryDirectory(dir=archive.parent) as temp:
        stage = Path(temp)
        unpack(archive, stage)
        bundle.verify_version(stage)
        stage_language(stage)
        shutil.copyfile(bundle.ROOT / "LICENSE", stage / "LICENSE.txt")
        shutil.copyfile(bundle.ROOT / "crates/rift-app/icons/rift.ico", stage / "rift.ico")
        subprocess.run([compiler(), "/Q", f"/DRiftVersion={bundle.VERSION}",
                        f"/DPayload={stage}", f"/O{stage}", str(bundle.ROOT / "tools/windows.iss")],
                       check=True, timeout=240)
        (stage / output.name).replace(output)
    return output


def smoke_test(setup, archive):
    """Exercise real installation and removal on a fresh, disposable GitHub runner."""
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("安装和卸载测试仅在 GitHub 托管的临时 Windows 构建机中运行")
    import winreg

    registry = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\R-Open-Source.Rift_is1"

    def installed_version():
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, registry, 0,
                                winreg.KEY_READ | winreg.KEY_WOW64_64KEY) as key:
                return winreg.QueryValueEx(key, "DisplayVersion")[0]
        except FileNotFoundError:
            return None

    programs = Path(os.environ["APPDATA"]) / "Microsoft/Windows/Start Menu/Programs/Rift.lnk"
    desktop = Path(os.environ["USERPROFILE"]) / "Desktop/Rift.lnk"
    if installed_version() is not None or any(p.exists() for p in (desktop, programs)):
        raise RuntimeError("临时构建机已有 Rift，请检查环境")
    flags = ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]
    with tempfile.TemporaryDirectory(prefix="Rift setup ") as temp:
        dest = Path(temp) / "Rift"
        for add_desktop in (False, True):
            tasks = ["/TASKS=desktopicon"] if add_desktop else []
            subprocess.run([str(setup), *flags, "/NOCLOSEAPPLICATIONS", f"/DIR={dest}", *tasks],
                           check=True, timeout=120)
            bundle.verify_version(dest)
            with zipfile.ZipFile(archive) as z:
                for name in z.namelist():
                    if (dest / name).read_bytes() != z.read(name):
                        raise RuntimeError(f"安装文件不一致 {name}")
            if (not programs.is_file() or desktop.is_file() != add_desktop
                    or installed_version() != bundle.VERSION):
                raise RuntimeError("快捷方式或 Windows 卸载信息不正确")
            marker = dest / "user-owned.txt"
            if not add_desktop:
                marker.write_text("keep")
                print("Verified fresh installation", bundle.VERSION)
            elif marker.read_text() != "keep":
                raise RuntimeError("覆盖安装丢失用户文件")
            else:
                print("Verified in-place reinstallation with desktop shortcut")
        uninstaller, = dest.glob("unins*.exe")
        subprocess.run([str(uninstaller), *flags], check=True, timeout=120)
        if (installed_version() is not None or any(p.exists() for p in
                [dest / "rift.exe", desktop, programs]) or marker.read_text() != "keep"):
            raise RuntimeError("卸载结果不正确")
        print("Verified uninstall and preservation of user files")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--smoke-test", action="store_true", help="在 GitHub 托管的 Windows 构建机上执行安装回归测试")
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("请在 Windows x64 构建机上运行")
    target = bundle.ROOT / os.environ.get("CARGO_TARGET_DIR", "target")
    package = target / "release/updates/rift-windows-x86_64.zip"
    installer = compile_setup(package)
    if args.smoke_test:
        smoke_test(installer, package)
    print(installer)
