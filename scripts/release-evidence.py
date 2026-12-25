#!/usr/bin/env python3
"""Generate an SPDX inventory/checksum bundle, or verify it with an explicit SSH trust key."""
import argparse
import hashlib
import json
import pathlib
import re
import shutil
import subprocess
import tempfile
import tomllib
from datetime import datetime, timezone

ROOT = pathlib.Path(__file__).resolve().parent.parent


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def command(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def bundle(binary, output, metadata):
    output.mkdir(parents=True, exist_ok=False)
    shutil.copy2(binary, output / "phc")
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
    checksums = {(p["name"], p["version"]): p.get("checksum") for p in lock["package"]}
    nodes = {n["id"] for n in metadata["resolve"]["nodes"]}
    packages = []
    ids = {}
    for p in metadata["packages"]:
        if p["id"] not in nodes:
            continue
        ident = "SPDXRef-" + re.sub(r"[^A-Za-z0-9.-]", "-", p["name"] + "-" + p["version"])
        ids[p["id"]] = ident
        package = {
            "SPDXID": ident, "name": p["name"], "versionInfo": p["version"],
            "downloadLocation": "NOASSERTION", "filesAnalyzed": False,
            "licenseConcluded": "NOASSERTION", "licenseDeclared": p["license"] or "NOASSERTION",
            "copyrightText": "NOASSERTION",
        }
        if checksums.get((p["name"], p["version"])):
            package["checksums"] = [{"algorithm": "SHA256", "checksumValue": checksums[p["name"], p["version"]]}]
        if p["source"] and p["source"].startswith("registry+"):
            package["externalRefs"] = [{"referenceCategory": "PACKAGE-MANAGER", "referenceType": "purl", "referenceLocator": f"pkg:cargo/{p['name']}@{p['version']}"}]
            # Registry license/notice files only. Never collect workspace/private metadata paths.
            base = pathlib.Path(p["manifest_path"]).parent
            for src in sorted(base.iterdir()):
                if src.is_file() and not src.is_symlink() and src.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE")):
                    dest = output / "notices" / (p["name"] + "-" + p["version"]) / src.name
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copyfile(src, dest)
        packages.append(package)
    epoch = int(command("git", "show", "-s", "--format=%ct", "HEAD"))
    stamp = datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    relationships = [{"spdxElementId": "SPDXRef-DOCUMENT", "relationshipType": "DESCRIBES", "relatedSpdxElement": ids[p]} for p in metadata["workspace_members"] if p in ids]
    for n in metadata["resolve"]["nodes"]:
        relationships.extend({"spdxElementId": ids[n["id"]], "relationshipType": "DEPENDS_ON", "relatedSpdxElement": ids[d]} for d in n["dependencies"] if d in ids)
    sbom = {
        "spdxVersion": "SPDX-2.3", "dataLicense": "CC0-1.0", "SPDXID": "SPDXRef-DOCUMENT",
        "name": "PHC resolved Rust dependency inventory",
        "documentNamespace": "https://spdx.org/spdxdocs/phc-" + sha(output / "phc"),
        "creationInfo": {"creators": ["Tool: phc-release-evidence-1"], "created": stamp},
        "documentComment": "Target-filtered resolved Cargo graph including build/dev dependencies; not a claim of exact linked contents or complete native provenance.",
        "packages": sorted(packages, key=lambda p: p["SPDXID"]),
        "relationships": sorted(relationships, key=lambda r: (r["spdxElementId"], r["relatedSpdxElement"])),
    }
    (output / "sbom.spdx.json").write_text(json.dumps(sbom, sort_keys=True, indent=2) + "\n")
    version = next(p["version"] for p in metadata["packages"]
                   if p["name"] == "phc-cli" and p["id"] in metadata["workspace_members"])
    shutil.copyfile(ROOT / "CHANGELOG.md", output / f"CHANGELOG-{version}.md")
    info = {
        "version": version,
        "head": command("git", "rev-parse", "HEAD"),
        "dirty": bool(command("git", "status", "--porcelain")),
        "lockfile_sha256": sha(ROOT / "Cargo.lock"),
        "binary_sha256": sha(output / "phc"),
        "source_sha256": json.loads(command("python3", "scripts/security-evidence.py"))["sha256"],
        "rustc": command("rustc", "-Vv"), "cargo": command("cargo", "-V"),
        "source_date_epoch": epoch,
        "provenance": "Local metadata only; verify hosted attestation or signed manifest independently.",
    }
    (output / "build-info.json").write_text(json.dumps(info, sort_keys=True, indent=2) + "\n")
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        shutil.copyfile(ROOT / name, output / name)
    files = sorted(p for p in output.rglob("*") if p.is_file())
    (output / "SHA256SUMS").write_text("".join(f"{sha(p)}  {p.relative_to(output).as_posix()}\n" for p in files))


def verify(directory, public_key):
    directory = directory.resolve()
    if any(p.is_symlink() for p in directory.rglob("*")):
        raise ValueError("symlinks are not permitted in a release bundle")
    manifest = directory / "SHA256SUMS"
    with tempfile.TemporaryDirectory() as tmp:
        allowed = pathlib.Path(tmp) / "allowed-signers"
        key = public_key.read_text().strip().split()
        if len(key) < 2 or not key[0].startswith(("ssh-", "ecdsa-")):
            raise ValueError("invalid verification key")
        allowed.write_text("phc-release " + " ".join(key[:2]) + "\n")
        with manifest.open("rb") as stream:
            subprocess.run(["ssh-keygen", "-Y", "verify", "-f", str(allowed), "-I", "phc-release", "-n", "phc-release", "-s", str(directory / "SHA256SUMS.sig")], stdin=stream, check=True)
    expected = set()
    for line in manifest.read_text().splitlines():
        digest, name = line.split("  ", 1)
        rel = pathlib.PurePosixPath(name)
        path = directory / name
        if not re.fullmatch(r"[0-9a-f]{64}", digest) or rel.is_absolute() or ".." in rel.parts or name in expected:
            raise ValueError("invalid checksum entry")
        if not path.resolve().is_relative_to(directory) or path.is_symlink() or not path.is_file() or sha(path) != digest:
            raise ValueError("artifact verification failed")
        expected.add(name)
    actual = {p.relative_to(directory).as_posix() for p in directory.rglob("*") if not p.is_dir()}
    if actual != expected | {"SHA256SUMS", "SHA256SUMS.sig"}:
        raise ValueError("unmanifested artifact files")
    if not {"phc", "sbom.spdx.json", "build-info.json", "LICENSE-MIT", "LICENSE-APACHE"} <= expected:
        raise ValueError("incomplete release bundle")
    print("Signature, complete manifest and artifact checksums verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="operation", required=True)
    make = sub.add_parser("bundle")
    make.add_argument("--binary", type=pathlib.Path, required=True)
    make.add_argument("--output", type=pathlib.Path, required=True)
    make.add_argument("--metadata", type=pathlib.Path, required=True)
    check = sub.add_parser("verify")
    check.add_argument("--directory", type=pathlib.Path, required=True)
    check.add_argument("--public-key", type=pathlib.Path, required=True)
    args = parser.parse_args()
    if args.operation == "bundle":
        bundle(args.binary, args.output, json.loads(args.metadata.read_text()))
    else:
        verify(args.directory, args.public_key)
