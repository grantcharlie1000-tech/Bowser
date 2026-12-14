#!/usr/bin/env python3
"""Install a built Linux binary, desktop entry and icon under one prefix."""

import argparse
import os
from pathlib import Path
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def install(path, data, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        tmp.write(data)
    os.chmod(tmp.name, mode)
    os.replace(tmp.name, path)
    print(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prefix", type=Path, default=Path.home() / ".local")
    parser.add_argument("--destdir", type=Path, help="stage files under this packaging root")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/bowser")
    args = parser.parse_args()
    prefix = args.prefix.absolute()
    target = args.destdir / prefix.relative_to("/") if args.destdir else prefix
    binary = prefix / "bin/bowser"
    if not args.binary.is_file():
        parser.error(f"build with cargo build --release --locked first, or pass --binary ({args.binary} missing)")
    if any(ord(c) < 32 for c in str(binary)):
        parser.error("the install path contains a control character")
    # The desktop spec unescapes the string, then parses quoting and field codes.
    command = "".join(("\\" if c in '\\"$\x60' else "") + c for c in str(binary))
    command = command.replace("\\", "\\\\").replace("%", "%%")
    entry = (ROOT / "packaging/linux/bowser.desktop").read_text(encoding="utf-8")
    entry = entry.replace("Exec=bowser", f'Exec="{command}"')
    install(target / "bin/bowser", args.binary.read_bytes(), 0o755)
    install(target / "share/icons/hicolor/512x512/apps/bowser.png", (ROOT / "icons/bowser.png").read_bytes())
    install(target / "share/applications/bowser.desktop", entry.encode("utf-8"))


if __name__ == "__main__":
    main()
