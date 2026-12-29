"""Create a per-user Windows installer from Rift's verified portable update."""
import argparse
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile

from tools import bundle


def filename(edition):
    names = {"online": "rift-windows-x86_64.zip", "offline": "rift-offline-windows-x86_64.zip"}
    return names[edition]


def unpack(archive, payload, edition="online"):
    """Only the four updater files can enter the payload from the archive."""
    if archive.name != filename(edition):
        raise ValueError("Windows 发行版本不一致")
    bundle.verify_archive(archive)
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


def compile_setup(archive, edition="online"):
    if not re.fullmatch(r"\d+\.\d+\.\d+", bundle.VERSION):
        raise ValueError("Windows 安装包需要三段式版本号")
    product = "Rift-Offline" if edition == "offline" else "Rift"
    output = archive.parent / f"{product}-Setup-{bundle.VERSION}-x64.exe"
    with tempfile.TemporaryDirectory(dir=archive.parent) as temp:
        stage = Path(temp)
        unpack(archive, stage, edition)
        bundle.verify_version(stage, edition)
        shutil.copyfile(bundle.ROOT / "vendor/inno-setup/ChineseSimplified.isl", stage / "ChineseSimplified.isl")
        shutil.copyfile(bundle.ROOT / "LICENSE", stage / "LICENSE.txt")
        shutil.copyfile(bundle.ROOT / "crates/rift-app/icons/rift.ico", stage / "rift.ico")
        subprocess.run([compiler(), "/Q", f"/DRiftVersion={bundle.VERSION}",
                        f"/DSetupName={output.stem}", f"/DRiftEdition={edition.title()}",
                        f"/DPayload={stage}", f"/O{stage}", str(bundle.ROOT / "tools/windows.iss")],
                       check=True, timeout=240)
        (stage / output.name).replace(output)
    return output


def smoke_test(setup, archive, edition):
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
            bundle.verify_version(dest, edition)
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
    parser.add_argument("--edition", choices=bundle.EDITIONS)
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("请在 Windows x64 构建机上运行")
    target = bundle.ROOT / os.environ.get("CARGO_TARGET_DIR", "target")
    for edition in (args.edition,) if args.edition else bundle.EDITIONS:
        package = target / "release/updates" / filename(edition)
        installer = compile_setup(package, edition)
        if args.smoke_test:
            smoke_test(installer, package, edition)
        print(installer)
