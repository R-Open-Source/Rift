"""Packaging regressions. Run from the repository root with python3 -m unittest tools.test_bundle."""
import hashlib
import json
from pathlib import Path
import plistlib
import zipfile
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from tools import bundle


class MacBundleTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="rift build ")
        self.addCleanup(temp.cleanup)
        self.build = Path(temp.name)
        self.primary = self.build / "Rift.app"
        (self.build / "rift").write_bytes(b"app")

    @patch("tools.bundle.subprocess.check_output")
    def test_reject_stale_binary_even_when_build_is_skipped(self, version):
        version.return_value = "Rift 0.0.1\n"
        with self.assertRaises(RuntimeError):
            bundle.verify_version(self.build, "online")
        version.side_effect = [f"Rift {bundle.VERSION}\n", "online\n", f"Rift {bundle.VERSION}\n", "offline\n"]
        bundle.verify_version(self.build, "online")
        with self.assertRaisesRegex(RuntimeError, "offline"):
            bundle.verify_version(self.build, "online")

    @patch("tools.bundle.subprocess.run")
    def test_editions_do_not_overwrite_one_another(self, commands):
        for edition in bundle.EDITIONS:
            (self.build / "rift").write_bytes(edition.encode())
            bundle.package_mac(self.build, release_asset=True, edition=edition)
        outputs = self.build / "updates"
        self.assertEqual(len(list(outputs.glob("*.zip"))), 2)
        for edition in bundle.EDITIONS:
            path = outputs / bundle.asset_name(edition)
            bundle.verify_archive(path)
            with zipfile.ZipFile(path) as archive:
                self.assertEqual(archive.read("Rift.app/Contents/MacOS/rift"), edition.encode())
                info = plistlib.loads(archive.read("Rift.app/Contents/Info.plist"))
                self.assertEqual(info["RiftEdition"], edition)
                self.assertEqual(info["CFBundleIdentifier"], bundle.BUNDLE_ID)

    @patch("tools.bundle.subprocess.run")
    @patch("tools.bundle.subprocess.check_output")
    def test_publish_beside_legacy_live_bundles(self, processes, commands):
        processes.return_value = ""
        first = bundle.package_mac(self.build)
        self.assertEqual(first, self.primary)
        info = first / "Contents/Info.plist"
        legacy = plistlib.loads(info.read_bytes())
        del legacy["RiftBuildRoot"]
        info.write_bytes(plistlib.dumps(legacy))
        main = "Contents/MacOS/rift"
        processes.return_value = f"{(first / main).as_posix()}\n"
        (self.build / "rift").write_bytes(b"new app")
        second = bundle.package_mac(self.build)
        self.assertNotEqual(second, first)
        self.assertEqual((first / main).read_bytes(), b"app")
        self.assertEqual((second / main).read_bytes(), b"new app")
        processes.return_value += f"{(second / main).as_posix()}\n"
        self.assertNotIn(bundle.mac_destination(self.build), (first, second))
        processes.return_value = f"{(second / main).as_posix()}\n"
        self.assertEqual(bundle.package_mac(self.build), first)
        self.assertEqual((first / main).read_bytes(), b"new app")
        self.assertIn("--verify", commands.call_args.args[0])

    @patch("tools.bundle.subprocess.run")
    @patch("tools.bundle.subprocess.check_output", return_value="")
    def test_build_includes_only_main_executable_even_with_legacy_artifacts(self, _processes, _commands):
        (self.build / "rtermx-plugins").mkdir()
        (self.build / "rtermx-plugins" / "plugin.toml").write_text("obsolete")
        (self.build / "rtermx-plugin-s3").write_bytes(b"obsolete")
        app = bundle.package_mac(self.build)
        files = {p.relative_to(app).as_posix() for p in app.rglob("*") if p.is_file()}
        self.assertEqual(files, {"Contents/MacOS/rift", "Contents/Info.plist",
                                 "Contents/Resources/rift-icon.png",
                                 *(f"Contents/Resources/Licenses/{name}" for name in bundle.LICENSES)})

    @patch("tools.bundle.subprocess.run")
    @patch("tools.bundle.subprocess.check_output", return_value="")
    def test_failed_verification_leaves_last_app_untouched(self, _processes, commands):
        bundle.package_mac(self.build)
        (self.build / "rift").write_bytes(b"unverified app")
        commands.side_effect = [None, subprocess.CalledProcessError(1, "codesign")]
        with self.assertRaises(subprocess.CalledProcessError):
            bundle.package_mac(self.build)
        self.assertEqual((self.primary / "Contents/MacOS/rift").read_bytes(), b"app")
        self.assertFalse(list(self.build.glob(".rift-build-*")))

    @patch("tools.bundle.subprocess.run")
    @patch("tools.bundle.subprocess.check_output")
    def test_live_pre_icon_updater_gets_a_launchable_sibling(self, processes, _commands):
        processes.return_value = ""
        current = bundle.package_mac(self.build)
        path = current / "Contents/Info.plist"
        legacy = plistlib.loads(path.read_bytes())
        del legacy["RiftUpdateFormat"]
        path.write_bytes(plistlib.dumps(legacy))
        exe = current / "Contents/MacOS/rift"
        processes.return_value = f"{exe.as_posix()}\n"
        (self.build / "rift").write_bytes(b"next")
        latest = bundle.package_mac(self.build)
        self.assertEqual(latest, self.build / "rift-next/Rift.app")
        self.assertEqual(exe.read_bytes(), b"app")
        self.assertFalse((self.build / ".rift-updates").exists())
        info = plistlib.loads((latest / "Contents/Info.plist").read_bytes())
        self.assertEqual(info["RiftBuildRoot"], bundle.build_root_id(latest.parent))
        self.assertEqual(info["RiftUpdateFormat"], bundle.MAC_UPDATE_FORMAT)
        self.assertEqual((latest / "Contents/MacOS/rift").read_bytes(), b"next")

    @patch("tools.bundle.subprocess.run")
    @patch("tools.bundle.subprocess.check_output")
    def test_running_app_gets_verified_in_place_update(self, processes, _commands):
        processes.return_value = ""
        first = bundle.package_mac(self.build)
        exe = first / "Contents/MacOS/rift"
        processes.return_value = f"{exe.as_posix()}\n"
        (self.build / "rift").write_bytes(b"new app")
        self.assertEqual(bundle.package_mac(self.build), first)
        self.assertEqual(exe.read_bytes(), b"app")
        self.assertFalse(list(self.build.glob("rift-next*")))
        folder = self.build / ".rift-updates"
        data = json.loads((folder / "latest.json").read_text())
        asset = folder / bundle.asset_name()
        self.assertEqual(data["size"], asset.stat().st_size)
        self.assertEqual(data["sha256"], hashlib.sha256(asset.read_bytes()).hexdigest())
        with zipfile.ZipFile(asset) as archive:
            self.assertEqual(archive.read("Rift.app/Contents/MacOS/rift"), b"new app")
            info = plistlib.loads(archive.read("Rift.app/Contents/Info.plist"))
            self.assertEqual(info["RiftBuild"], data["build"])
            self.assertEqual(info["RiftBuildRoot"], bundle.build_root_id(self.build))

    @patch("tools.bundle.subprocess.run")
    def test_staging_a_different_edition_does_not_switch_the_development_channel(self, commands):
        path = self.build / ".rift-updates"
        for edition in bundle.EDITIONS:
            bundle.package_mac(self.build, stage_update=True, edition=edition)
        for edition, name in (("offline", "latest-offline.json"), ("online", "latest.json")):
            self.assertEqual(json.loads((path / name).read_bytes())["asset"], bundle.asset_name(edition))

    @patch("tools.bundle.subprocess.run")
    def test_distributed_asset_has_no_local_update_channel(self, _commands):
        dest = bundle.package_mac(self.build, release_asset=True)
        with zipfile.ZipFile(dest) as archive:
            info = plistlib.loads(archive.read("Rift.app/Contents/Info.plist"))
            self.assertEqual(info["CFBundleDisplayName"], "Rift")
            self.assertEqual(info["CFBundleName"], "Rift")
            self.assertEqual(info["CFBundleExecutable"], "rift")
            self.assertEqual(info["CFBundleIdentifier"], "io.ayasukaran.rtermx.local")
            self.assertIn("Rift.app/Contents/MacOS/rift", archive.namelist())
            self.assertTrue(dest.name.startswith("rift-"))
            self.assertNotIn("RiftBuildRoot", info)
            self.assertEqual(info["CFBundleShortVersionString"], bundle.VERSION)
            self.assertEqual(info["CFBundleVersion"], bundle.VERSION)
        self.assertFalse(self.primary.exists())
        data = json.loads(dest.with_suffix(".json").read_text())
        self.assertNotIn("build", data)
        self.assertEqual(data["asset"], dest.name)
        self.assertEqual(data["version"], bundle.VERSION)
        self.assertEqual(data["sha256"], hashlib.sha256(dest.read_bytes()).hexdigest())

    @patch("tools.bundle.subprocess.check_output", side_effect=OSError("no ps"))
    def test_unknown_process_state_never_replaces_primary(self, _processes):
        self.assertNotEqual(bundle.mac_destination(self.build), self.primary)
