#!/usr/bin/env python3
"""Synthetic signing fixtures only; never uses a maintainer/release private key."""
import importlib.util
import pathlib
import subprocess
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("release_evidence", pathlib.Path(__file__).parents[1] / "release-evidence.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class VerificationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temp.name)
        self.key = self.root / "test-key"
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(self.key)], check=True)
        self.directory = self.root / "bundle"
        self.directory.mkdir()
        for name in ("phc", "sbom.spdx.json", "build-info.json", "LICENSE-MIT", "LICENSE-APACHE"):
            (self.directory / name).write_bytes(b"synthetic test fixture")
        self.manifest = self.directory / "SHA256SUMS"
        self.manifest.write_text("".join(f"{release.sha(p)}  {p.name}\n" for p in sorted(self.directory.iterdir()) if p != self.manifest))
        self.sign()

    def tearDown(self):
        self.temp.cleanup()

    def sign(self):
        self.manifest.with_suffix(".sig").unlink(missing_ok=True)
        subprocess.run(["ssh-keygen", "-Y", "sign", "-f", str(self.key), "-n", "phc-release", str(self.manifest)], check=True, capture_output=True)

    def verify(self):
        release.verify(self.directory, self.key.with_suffix(".pub"))

    def test_signed_complete_bundle(self):
        self.verify()

    def test_tampering_rejected(self):
        (self.directory / "phc").write_bytes(b"tampered")
        with self.assertRaises(ValueError): self.verify()

    def test_unsigned_and_wrong_key_rejected(self):
        other = self.root / "other"
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(other)], check=True)
        with self.assertRaises(subprocess.CalledProcessError): release.verify(self.directory, other.with_suffix(".pub"))
        (self.directory / "SHA256SUMS.sig").unlink()
        with self.assertRaises(subprocess.CalledProcessError): self.verify()

    def test_unmanifested_file_rejected(self):
        (self.directory / "unexpected").write_bytes(b"extra")
        with self.assertRaises(ValueError): self.verify()

    def test_unmanifested_symlink_directory_rejected(self):
        outside = self.root / "outside"
        outside.mkdir()
        (self.directory / "escape").symlink_to(outside, target_is_directory=True)
        with self.assertRaises(ValueError): self.verify()

    def test_signed_traversal_rejected(self):
        self.manifest.write_text("0" * 64 + "  ../outside\n")
        self.sign()
        with self.assertRaises(ValueError): self.verify()


if __name__ == "__main__":
    unittest.main()
