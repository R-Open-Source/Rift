"""Portable checks for the Windows installer payload. No install runs on the developer's PC."""
import hashlib
import json
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch
import zipfile

from tools import bundle, windows_installer as win


class WindowsInstallerTests(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory(prefix="Rift 安装 ")
        self.addCleanup(root.cleanup)
        self.build = Path(root.name)
        self.payload = self.build / "payload"
        # A minimal PE header to test the package boundary on any CI platform.
        image = bytearray(256)
        image[:2] = b"MZ"
        struct.pack_into("<I", image, 60, 128)
        image[128:134] = b"PE\0\0\x64\x86"
        struct.pack_into("<H", image, 128 + 24, 0x20B)
        struct.pack_into("<H", image, 128 + 92, 2)
        self.binary = self.build / "rift.exe"
        self.binary.write_bytes(image)
        self.archive = self.package()

    def package(self):
        with patch.object(bundle.sys, "platform", "win32"), patch.object(bundle.platform, "machine", return_value="AMD64"):
            return bundle.update_asset(self.build)

    def test_setup_and_updater_share_exactly_one_payload(self):
        win.unpack(self.archive, self.payload)
        self.assertEqual((self.payload / "rift.exe").read_bytes(), self.binary.read_bytes())
        for name, license_file in bundle.LICENSES.items():
            notice = (self.payload / "Licenses" / name).read_bytes()
            self.assertEqual(notice, bundle.license_bytes(name))
            self.assertIn(license_file.read_bytes(), notice)
        self.assertIn((bundle.ROOT / "vendor/fonts/JetBrainsMonoNerdFontMono/NERD-FONTS-LICENSE").read_bytes(),
                      (self.payload / "Licenses/JetBrainsMono.txt").read_bytes())

    def test_chinese_messages_are_available_offline(self):
        language = bundle.ROOT / "vendor/inno-setup/ChineseSimplified.isl"
        data = language.read_bytes()
        self.assertTrue(data.startswith(b"\xef\xbb\xbf"))
        messages = data.decode("utf-8-sig").splitlines()
        self.assertIn("LanguageName=简体中文", messages)
        self.assertIn("LanguageID=$0804", messages)
        for name in ("CreateDesktopIcon", "AdditionalIcons", "LaunchProgram"):
            self.assertTrue(any(line.startswith(name + "=") for line in messages))
        self.assertIn(r'{#Payload}\ChineseSimplified.isl', (bundle.ROOT / "tools/windows.iss").read_text())

    def test_installer_stages_its_own_messages_and_removes_them_after_compilation(self):
        name = f"Rift-Setup-{bundle.VERSION}-x64.exe"

        def compile_stub(args, **kwargs):
            location, = (arg for arg in args if arg.startswith("/DPayload="))
            stage = Path(location.removeprefix("/DPayload="))
            language = bundle.ROOT / "vendor/inno-setup/ChineseSimplified.isl"
            self.assertEqual((stage / language.name).read_bytes(), language.read_bytes())
            self.assertEqual((stage / "rift.exe").read_bytes(), self.binary.read_bytes())
            self.assertTrue((stage / "rift.ico").is_file())
            (stage / name).write_bytes(b"installer")

        with patch.object(bundle, "verify_version"), patch.object(win, "compiler", return_value="ISCC.exe"), \
                patch.object(win.subprocess, "run", side_effect=compile_stub):
            setup = win.compile_setup(self.archive)
        self.assertEqual(setup.name, name)
        self.assertEqual(setup.read_bytes(), b"installer")
        self.assertFalse(list(self.build.rglob("ChineseSimplified.isl")))

    def test_offline_requires_its_own_package_and_record(self):
        with self.assertRaisesRegex(ValueError, "发行版本"):
            win.unpack(self.archive, self.payload, "offline")
        with patch.object(bundle.sys, "platform", "win32"), patch.object(bundle.platform, "machine", return_value="AMD64"):
            offline = bundle.update_asset(self.build, edition="offline")
        self.assertEqual(offline.name, "rift-offline-windows-x86_64.zip")
        self.assertNotEqual(offline, self.archive)
        win.unpack(offline, self.payload, "offline")

    def test_bad_digest_never_reaches_installer(self):
        with self.archive.open("ab") as stream:
            stream.write(b"corrupt")
        with self.assertRaisesRegex(ValueError, "清单"):
            win.unpack(self.archive, self.payload)
        self.assertFalse(self.payload.exists())

    def test_console_or_wrong_architecture_cannot_be_packaged(self):
        clean = self.binary.read_bytes()
        for offset, value in ((92, 3), (4, 0x14C)):
            bad = bytearray(clean)
            struct.pack_into("<H", bad, 128 + offset, value)
            self.binary.write_bytes(bad)
            with self.assertRaisesRegex(ValueError, "x64"):
                win.unpack(self.package(), self.payload)

    def test_unexpected_files_are_rejected_before_extraction(self):
        with zipfile.ZipFile(self.archive, "a") as z:
            z.writestr("extra.exe", b"unrelated")
        meta_file = self.archive.with_suffix(".json")
        meta = json.loads(meta_file.read_bytes())
        meta.update(sha256=hashlib.sha256(self.archive.read_bytes()).hexdigest(),
                    size=self.archive.stat().st_size)
        meta_file.write_text(json.dumps(meta))
        with self.assertRaisesRegex(ValueError, "列表"):
            win.unpack(self.archive, self.payload)
        self.assertFalse(self.payload.exists())
