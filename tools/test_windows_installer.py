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
            self.assertEqual((self.payload / "Licenses" / name).read_bytes(), license_file.read_bytes())

    def test_language_is_staged_in_the_installer_workdir(self):
        entry = "LanguageName=简体中文\n".encode()
        with patch.object(win, "urlopen") as request, patch.object(
                win, "LANGUAGE_SHA256", hashlib.sha256(entry).hexdigest()):
            request.return_value.__enter__.return_value.read.return_value = entry
            win.stage_language(self.build)
        self.assertEqual((self.build / "ChineseSimplified.isl").read_bytes(), b"\xef\xbb\xbf" + entry)
        self.assertIn(r'{#Payload}\ChineseSimplified.isl', (bundle.ROOT / "tools/windows.iss").read_text())

    def test_language_digest_mismatch_never_reaches_compiler(self):
        with patch.object(win, "urlopen") as request:
            request.return_value.__enter__.return_value.read.return_value = b"not a language file"
            with self.assertRaisesRegex(ValueError, "中文语言文件校验失败"):
                win.stage_language(self.build)
        self.assertFalse((self.build / "ChineseSimplified.isl").exists())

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
