"""Packs the release archives in dist/ into one .mcpb file and writes server.json for the
MCP registry. Run on a Mac after scripts/build-release.sh: python3 scripts/build-mcpb.py
"""

import hashlib
import io
import json
import pathlib
import subprocess
import tarfile
import tempfile
import zipfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
DIST = ROOT / "dist"
REPO = "https://github.com/Shera99/terrula"


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def program(name):
    """The program inside a release archive, once the archive matches its checksum."""
    data = (DIST / name).read_bytes()
    if f"{sha256(data)}  {name}" not in (DIST / "SHA256SUMS").read_text().splitlines():
        raise SystemExit(f"{name} does not match SHA256SUMS")
    folder = name.removesuffix(".zip").removesuffix(".tar.gz")
    if name.endswith(".zip"):
        return zipfile.ZipFile(io.BytesIO(data)).read(f"{folder}/terrula.exe")
    return tarfile.open(fileobj=io.BytesIO(data)).extractfile(f"{folder}/terrula").read()


def universal(*builds):
    """One macOS program for Apple silicon and Intel."""
    with tempfile.TemporaryDirectory() as tmp:
        parts = [pathlib.Path(tmp, str(i)) for i in range(len(builds))]
        for path, data in zip(parts, builds):
            path.write_bytes(data)
        out = pathlib.Path(tmp, "out")
        subprocess.run(["lipo", "-create", *parts, "-output", out], check=True)
        return out.read_bytes()


def main():
    manifest = (ROOT / "mcpb/manifest.json").read_bytes()
    info = json.loads(manifest)
    version = info["version"]
    if f'\nversion = "{version}"\n' not in (ROOT / "Cargo.toml").read_text():
        raise SystemExit("mcpb/manifest.json and Cargo.toml have different versions")
    name = f"terrula-{version}"
    files = {
        "manifest.json": manifest,
        "LICENSE": (ROOT / "LICENSE").read_bytes(),
        "server/terrula": universal(
            program(f"{name}-aarch64-apple-darwin.tar.gz"),
            program(f"{name}-x86_64-apple-darwin.tar.gz"),
        ),
        "server/terrula.exe": program(f"{name}-x86_64-pc-windows-gnu.zip"),
        "server/terrula-linux": (ROOT / "mcpb/terrula-linux").read_bytes(),
        "server/terrula-linux-x86_64": program(f"{name}-x86_64-unknown-linux-musl.tar.gz"),
        "server/terrula-linux-aarch64": program(f"{name}-aarch64-unknown-linux-musl.tar.gz"),
    }
    bundle = DIST / f"{name}.mcpb"
    with zipfile.ZipFile(bundle, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for path, data in files.items():
            # A fixed date, so that the same input always gives the same file.
            entry = zipfile.ZipInfo(path, (2020, 1, 1, 0, 0, 0))
            entry.compress_type = zipfile.ZIP_DEFLATED
            entry.create_system = 3
            entry.external_attr = (0o100755 if path.startswith("server/") else 0o100644) << 16
            z.writestr(entry, data)
    server = {
        "$schema": "https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json",
        "name": "io.github.Shera99/terrula",
        "title": info["display_name"],
        "description": info["description"],
        "version": version,
        "repository": {"url": REPO, "source": "github"},
        "websiteUrl": REPO,
        "packages": [
            {
                "registryType": "mcpb",
                "identifier": f"{REPO}/releases/download/v{version}/{bundle.name}",
                "version": version,
                "fileSha256": sha256(bundle.read_bytes()),
                "transport": {"type": "stdio"},
            }
        ],
    }
    (ROOT / "server.json").write_text(json.dumps(server, indent=2) + "\n")
    print(bundle.name, bundle.stat().st_size, server["packages"][0]["fileSha256"])


main()
