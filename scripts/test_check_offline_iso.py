"""Local regression tests for the offline image check, without building an ISO."""

import importlib.util
import json
import pathlib
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "check_offline_iso", pathlib.Path(__file__).with_name("check-offline-iso.py"))
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


class OfflineCheckTests(unittest.TestCase):
    def test_hibernation_uses_the_generated_swap_layout(self):
        args, edits = check.VARIANTS["hibernation"]
        self.assertIn("--hibernation", args)
        self.assertFalse(edits)
        self.assertIn("subvol=@swap", check.dual_boot_filesystems(False, True))
        self.assertNotIn("/swap", check.dual_boot_filesystems(False, False))
        self.assertNotIn("/swap", check.dual_boot_filesystems(True, True))

    def test_profiles_are_passed_to_the_installer(self):
        with patch.object(check, "hardware_profiles", return_value=["example-laptop"]):
            variants, _ = check.profile_variants()
            self.assertTrue(variants)
            for args, _ in variants.values():
                self.assertEqual(args, ["--hardware-profile", "example-laptop"])

    def test_installer_is_the_binary_cargo_just_built(self):
        executable = "/custom/target/debug/vexel-install"
        messages = [
            {"reason": "compiler-artifact", "target": {"name": "other"}, "executable": "/other"},
            {"reason": "compiler-artifact", "target": {"name": "vexel-install"},
             "executable": executable},
            {"reason": "build-finished", "success": True},
        ]
        with patch.object(check, "run", return_value="\n".join(map(json.dumps, messages))):
            self.assertEqual(check.installer_binary(), executable)

    def test_unknown_profile_fails_instead_of_disappearing_from_the_matrix(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(check, "REPO", pathlib.Path(tmp)):
            probe = check.REPO / "crates/vexel-install/src/probe.rs"
            probe.parent.mkdir(parents=True)
            probe.write_text('pub fn match_nixos_hardware_profile() {\n'
                             '    exact("example-laptop")\n}\n'
                             'fn wifi() { "wpa-psk" }\n')
            with patch.object(check, "run", return_value='["example-laptop"]'):
                self.assertEqual(check.hardware_profiles(), ["example-laptop"])
            with patch.object(check, "run", return_value="[]"):
                with self.assertRaisesRegex(SystemExit, "example-laptop"):
                    check.hardware_profiles()


if __name__ == "__main__":
    unittest.main()
