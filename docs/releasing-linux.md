# Publish a Linux release

Linux has its own branch, version suffix, assets and update record. A Linux release must leave `main`, the latest Windows release and `stable/release.json` unchanged.

## Build and verify

Work on `linux-support` in a clean checkout. For a new package of the same Cargo version, increase the positive integer in `packaging/linux/revision`. Review `packaging/linux/release-notes.md`. Commit the intended source and run the [Linux tests](linux.md#test).

```sh
cargo build --release --locked
python3 tools/package-linux.py
python3 tools/release-linux.py
```

The release check compares the executable in the archive and Debian package with the updater asset, checks the version, desktop launcher and digests, and prints the release tag. The default command works offline. Run the desktop tests on the extracted package as well. Use a test display and a temporary home directory.

## Stage the tag and update record

Only tag a build that passed verification. Keep its source commit separate from the record that advertises the new version. For x86-64, run these commands from the clean source commit.

```sh
tag="linux-v$(target/release/bowser --build-version)"
git tag -a "$tag" -m "Bowser for Linux $tag"
cp target/linux/linux-x86_64.json stable/linux-x86_64.json
git add -- stable/linux-x86_64.json
git commit -m "Pin $tag on the Linux update channel"
```

For an ARM64 build, use `linux-aarch64.json` and a separate revision for a separate release. A release tag must be unique. Keep the matching output files until users can download the release.

## Publish

Use the GitHub CLI with write access to `grantcharlie1000-tech/Bowser`. The release command requires the source tag and a clean branch whose only change after the tag is the matching update record. Keep the files created by the verified build in `target/linux`, or pass their directory with `--out`.

```sh
python3 tools/release-linux.py --publish
```

The command pushes the source and tag to the Linux branch, creates a separate GitHub release with `--latest=false`, downloads the published assets and compares them with the tested files. It pushes the record only after those checks pass. It never force-pushes or replaces assets. If publication stops, inspect the remote tag, branch and release before retrying. Do not reuse a published version for different bytes.

For an end-to-end update, use a prior installed version in an isolated account. Select **Check** in `bowser://settings/updates`, then **Restart**. Verify the new revision in About and check that the session was restored. The release record uses the HTTPS GitHub repository as its trust root.

## Add the CachyOS and Arch Linux package

After publishing the x86-64 archive, set `pkgver`, `pkgrel` and the archive SHA-256 in `packaging/linux/arch/PKGBUILD`. Use the digest from the verified local build. On an updated Arch system with `base-devel`, run these commands as a regular user.

```sh
cd packaging/linux/arch
makepkg -s
pkg=$(makepkg --packagelist)
sha256sum "$(basename "$pkg")" > "$pkg.sha256"
sudo pacman -U "$pkg"
bowser --build-version
```

Compare the installed binary with the Linux updater digest. Test the launcher before uploading the package and its checksum to the matching Linux release. Keep the original archive and update record unchanged.
