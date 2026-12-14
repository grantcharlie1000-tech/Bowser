#!/usr/bin/env python3
"""Make the Linux desktop, installer and updater files. Publishes nothing."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
REPOSITORY = "grantcharlie1000-tech/Bowser"
ARCHITECTURES = {62: ("x86_64", "amd64"), 183: ("aarch64", "arm64")}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=ROOT / "target/linux")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/bowser")
    args = parser.parse_args()
    binary = args.binary.resolve()
    data = binary.read_bytes()
    machine = int.from_bytes(data[18:20], "little")
    if (not data.startswith(b"\x7fELF\x02\x01\x01") or machine not in ARCHITECTURES
            or not 64 <= len(data) <= 64 * 1024 * 1024):
        parser.error("expected a Linux x86-64 or arm64 release executable up to 64 MiB")
    arch, deb_arch = ARCHITECTURES[machine]
    release = subprocess.check_output([binary, "--version"], text=True).strip()
    if not re.fullmatch(r"Bowser [0-9]+\.[0-9]+\.[0-9]+", release):
        parser.error("unexpected Bowser version")
    version = release.split()[1]
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text())
    if version != cargo["package"]["version"]:
        parser.error("rebuild Bowser with the version in Cargo.toml")
    revision = int((ROOT / "packaging/linux/revision").read_text())
    if not 0 < revision < 2**32:
        parser.error("invalid Linux package revision")
    build = f"{version}-{revision}"
    if subprocess.check_output([binary, "--build-version"], text=True, timeout=10).strip() != build:
        parser.error("rebuild Bowser after changing the Linux package revision")
    os.umask(0o022)
    out = args.out
    out.mkdir(parents=True, exist_ok=True)
    executable = out / f"bowser-linux-{arch}"
    executable.write_bytes(data)
    executable.chmod(0o755)
    pin = dict(repository=REPOSITORY, platform=f"linux-{arch}", version=version,
               revision=revision, bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
    record = out / f"linux-{arch}.json"
    record.write_text(json.dumps(pin, indent=2) + "\n")
    package = out / f"bowser_{build}_{deb_arch}.deb"
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp) / "root"
        subprocess.run([sys.executable, ROOT / "tools/install-linux.py", "--binary", executable,
                        "--prefix", "/usr", "--destdir", stage], check=True)
        docs = stage / "usr/share/doc/bowser"
        docs.mkdir(parents=True)
        for name in ("linux.md", "releasing-linux.md"):
            shutil.copyfile(ROOT / "docs" / name, docs / name)
        control = stage / "DEBIAN"
        control.mkdir()
        (control / "control").write_text(f"""Package: bowser
Version: {build}
Architecture: {deb_arch}
Section: web
Priority: optional
Maintainer: Local build <local@localhost>
Depends: libwebkitgtk-6.0-4 (>= 2.42), libjavascriptcoregtk-6.0-1, libgtk-4-1, libglib2.0-0t64, libpango-1.0-0, libgdk-pixbuf-2.0-0, libcairo2, libgraphene-1.0-0, libsoup-3.0-0, libgcc-s1, libc6 (>= 2.39), ca-certificates, curl, coreutils, tesseract-ocr, tesseract-ocr-eng, libsecret-tools
Recommends: gnome-keyring, gstreamer1.0-plugins-good, gstreamer1.0-libav
Suggests: chromium | chromium-browser
Homepage: https://github.com/{REPOSITORY}
Description: Bowser experimental web browser
 Native Linux build with GTK 4, WebKitGTK and the Bowser local agent.
""")
        subprocess.run(["dpkg-deb", "--root-owner-group", "--build", stage, package], check=True)
    # The archive also works without a Debian package manager. Keep the
    # installer's relative paths so the same script works after extraction.
    folder = f"bowser-{build}-linux-{arch}"
    archive = out / f"{folder}.tar.gz"
    with tarfile.open(archive, "w:gz") as bundle:
        def metadata(info):
            info.uid = info.gid = 0
            info.uname = info.gname = "root"
            info.mode = 0o755 if info.name.endswith("/bowser") else 0o644
            return info

        bundle.add(executable, f"{folder}/bowser", filter=metadata)
        for path in ["tools/install-linux.py", "packaging/linux/bowser.desktop", "icons/bowser.png", "docs/linux.md", "docs/releasing-linux.md"]:
            bundle.add(ROOT / path, f"{folder}/{path}", filter=metadata)
    sums = []
    for path in (package, archive, executable, record):
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums.append(f"{digest}  {path.name}\n")
    package.with_suffix(".deb.sha256").write_text(sums[0])
    (out / f"SHA256SUMS-linux-{arch}").write_text("".join(sums))
    print(f"Prepared {out} for linux-v{build}")


if __name__ == "__main__":
    main()
