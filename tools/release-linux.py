#!/usr/bin/env python3
"""Verify Linux release files locally. Only --publish can change GitHub."""

import argparse
import hashlib
import json
from pathlib import Path
import platform
import subprocess
import sys
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
REPO = "grantcharlie1000-tech/Bowser"
BRANCH = "linux-support"
DEBIAN = {"x86_64": "amd64", "aarch64": "arm64"}


def require(ok, problem):
    if not ok:
        raise SystemExit(f"Linux release check failed. {problem}")


def run(*args):
    subprocess.run(args, cwd=ROOT, check=True)


def read(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def digest(path):
    with path.open("rb") as data:
        return hashlib.file_digest(data, "sha256").hexdigest()


def verify(out, arch, build):
    binary = out / f"bowser-linux-{arch}"
    record = out / f"linux-{arch}.json"
    deb = out / f"bowser_{build}_{DEBIAN[arch]}.deb"
    folder = f"bowser-{build}-linux-{arch}"
    archive = out / f"{folder}.tar.gz"
    checksum = deb.with_suffix(".deb.sha256")
    manifest = out / f"SHA256SUMS-linux-{arch}"
    assets = [deb, archive, binary, record, checksum, manifest]
    for path in assets:
        require(path.is_file() and not path.is_symlink(), f"Missing or linked release file {path.name}")
    with binary.open("rb") as data:
        elf = data.read(20)
    machine = {"x86_64": 62, "aarch64": 183}[arch]
    require(elf.startswith(b"\x7fELF\x02\x01\x01") and int.from_bytes(elf[18:20], "little") == machine,
            "The updater is for a different CPU or is not an ELF executable")
    lines = [f"{digest(p)}  {p.name}\n" for p in assets[:4]]
    require(checksum.read_text() == lines[0], "Incorrect Debian checksum")
    require(manifest.read_text() == "".join(lines), "Incorrect SHA256SUMS file")
    version, revision = build.split("-")
    expected = dict(repository=REPO, version=version, revision=int(revision), platform=f"linux-{arch}",
                    bytes=binary.stat().st_size, sha256=digest(binary))
    require(json.loads(record.read_bytes()) == expected, "The updater record does not match this build")
    require(read("dpkg-deb", "--field", deb, "Package") == "bowser", "Unexpected package name")
    require(read("dpkg-deb", "--field", deb, "Version") == build, "Incorrect Debian package version")
    require(read("dpkg-deb", "--field", deb, "Architecture") == DEBIAN[arch], "Wrong CPU")
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp)
        run("dpkg-deb", "--extract", deb, stage)
        installed = stage / "usr/bin/bowser"
        require(installed.stat().st_mode & 0o7777 == 0o755 and not installed.is_symlink(),
                "Unexpected executable permissions")
        require(digest(installed) == expected["sha256"], "The installed executable differs")
        run("desktop-file-validate", stage / "usr/share/applications/bowser.desktop")
        for name in ("linux.md", "releasing-linux.md"):
            require((stage / "usr/share/doc/bowser" / name).read_bytes() == (ROOT / "docs" / name).read_bytes(),
                    f"Debian package needs the current {name}")
    with tarfile.open(archive, "r:gz") as bundle:
        paths = {"bowser": binary}
        for name in ("tools/install-linux.py", "packaging/linux/bowser.desktop", "icons/bowser.png",
                     "docs/linux.md", "docs/releasing-linux.md"):
            paths[name] = ROOT / name
        require(sorted(bundle.getnames()) == sorted(f"{folder}/{p}" for p in paths), "Unexpected archive contents")
        for name, path in paths.items():
            member = bundle.getmember(f"{folder}/{name}")
            require(member.isfile() and member.size == path.stat().st_size, f"Invalid archive file {name}")
            require(member.mode == (0o755 if name == "bowser" else 0o644), f"Incorrect permissions on {name}")
            with bundle.extractfile(member) as data:
                require(hashlib.file_digest(data, "sha256").hexdigest() == digest(path), f"Archive differs at {name}")
    return record, assets


def publish(tag, record, assets):
    # The tag identifies the source. Only a verified public release can move
    # the Linux pin, and the refspecs can never select the Windows branch.
    ref = f"refs/heads/{BRANCH}"
    tagref = f"refs/tags/{tag}"
    pin = f"stable/{record.name}"
    require(read("git", "symbolic-ref", "HEAD") == ref, f"Switch to {BRANCH}")
    require(not read("git", "status", "--porcelain"), "The checkout has uncommitted changes")
    origin = read("git", "remote", "get-url", "--push", "--all", "origin").removesuffix(".git")
    require(origin in {f"https://github.com/{REPO}", f"git@github.com:{REPO}"}, "Check the origin push URL")
    source = read("git", "rev-parse", "--verify", tagref + "^{commit}")
    head = read("git", "rev-parse", "--verify", "HEAD")
    require(read("git", "rev-list", "--parents", "-1", head) == f"{head} {source}", "Tag the parent of the pin commit")
    require(read("git", "diff", "--name-only", source, head) == pin, "Expected one Linux pin change")
    require(record.read_bytes() == (ROOT / pin).read_bytes(), "The committed pin differs from the verified build")
    expected = {asset.name: digest(asset) for asset in assets}
    require(read("gh", "api", "--hostname", "github.com", f"repos/{REPO}", "--jq", ".permissions.push") == "true", "GitHub write access required")
    # Use the account that passed the API check for these two HTTPS pushes.
    # Leave the user's Git configuration and any SSH remote unchanged.
    git = ["git"]
    if origin.startswith("https://"):
        git.extend(["-c", "credential.https://github.com.helper=",
                    "-c", "credential.https://github.com.helper=!gh auth git-credential"])
    run(*git, "push", "--no-follow-tags", "--atomic", "origin", f"{source}:{ref}", f"{tagref}:{tagref}")
    run("gh", "release", "create", tag, "--repo", REPO, "--verify-tag", "--latest=false",
        "--title", f"Bowser for Linux {tag.removeprefix('linux-v')}",
        "--notes-file", ROOT / "packaging/linux/release-notes.md", *assets)
    public = read("gh", "api", "--hostname", "github.com", f"repos/{REPO}/releases/tags/{tag}",
                  "--jq", "select(.draft == false and .prerelease == false) | .tag_name")
    require(public == tag, "GitHub did not publish the expected release")
    with tempfile.TemporaryDirectory() as tmp:
        run("gh", "release", "download", tag, "--repo", REPO, "--dir", tmp)
        for name, sha256 in expected.items():
            require(digest(Path(tmp) / name) == sha256, f"Published file differs at {name}")
    run(*git, "push", "--no-follow-tags", "origin", f"{head}:{ref}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=ROOT / "target/linux")
    parser.add_argument("--publish", action="store_true", help="push the Linux branch and tag, publish and verify the release, then push its pin")
    args = parser.parse_args()
    arch = platform.machine()
    require(arch in DEBIAN, "Use an x86-64 or ARM64 Linux build host")
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
    revision = int((ROOT / "packaging/linux/revision").read_text())
    require(0 < revision < 2**32, "Invalid package revision")
    build = f"{version}-{revision}"
    tag = f"linux-v{build}"
    record, assets = verify(args.out.resolve(), arch, build)
    print(f"Verified {len(assets)} files for {tag} on {arch}", flush=True)
    if args.publish:
        publish(tag, record, assets)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as e:
        sys.exit(f"Linux release stopped. {e}")
