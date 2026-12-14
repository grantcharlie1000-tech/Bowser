# Bowser on Linux

The Linux build uses GTK 4 for the browser controls and WebKitGTK 6.0 for web pages. It shares Rust code with the Windows build for navigation, tabs, workspaces, session recovery, profiles, local data, filtering and the agent protocol.

## Build and run

Use a current stable Rust toolchain and a desktop session with D-Bus. The build needs the development files for WebKitGTK 6.0 version 2.42 or later. The 4.0 and 4.1 packages use GTK 3 and do not work here.

On Debian 13 or Ubuntu 24.04, install the build dependencies.

```sh
sudo apt update
sudo apt install build-essential pkg-config libwebkitgtk-6.0-dev curl ca-certificates tesseract-ocr tesseract-ocr-eng
```

On Fedora, use `sudo dnf install gcc pkgconf-pkg-config webkitgtk6.0-devel curl ca-certificates tesseract tesseract-langpack-eng`.

From the repository root, build Bowser and run it in a separate development profile.

```sh
cargo build --release --locked
./target/release/bowser --dev
```

For the regular profile, omit `--dev`. You can pass HTTP and HTTPS addresses, file URLs, and local file paths. Put flags before the first address.

```sh
./target/release/bowser https://example.org
./target/release/bowser --new-window tests/fixtures/agent/page.html
./target/release/bowser --guest
```

WebKit, GTK, GStreamer and the certificate store come from your distribution. Keep those packages up to date. For more audio and video formats on Debian or Ubuntu, install `gstreamer1.0-plugins-good`, `gstreamer1.0-plugins-bad` and `gstreamer1.0-libav`. Codec availability depends on the distribution. Allow WebKit to start its sandboxed subprocesses.

## Install the desktop launcher

After a release build, run `python3 tools/install-linux.py`. This installs the executable under `~/.local/bin` and the application menu entry and icon under `~/.local/share`. The launcher uses an absolute path. Select Bowser in your desktop's default application settings if you want it to open links from other apps.

The installer also accepts `--prefix`, `--destdir` and `--binary`. For example, package maintainers can stage a system install with `python3 tools/install-linux.py --prefix /usr --destdir "$PWD/target/stage"`.

To update from source, rebuild and repeat the install. To uninstall a user install, remove these three files and the optional update folder described below. This keeps your profiles and downloads.

- `~/.local/bin/bowser`
- `~/.local/share/applications/bowser.desktop`
- `~/.local/share/icons/hicolor/512x512/apps/bowser.png`

## Linux updates

Open **Settings → Updates** in an installed copy. **Check and install now** requests one check. Automatic updates are off by default. When you enable them, Bowser checks immediately if a check is due. It also checks 45 seconds after startup and then once an hour while running. All regular profiles share this preference. Closing all windows and opening Bowser again starts the verified release.

The updater works for a regular user with Bowser in `/usr/bin`, `/usr/local/bin` or `~/.local/bin`. It skips root, development, guest, agent and custom data directory launches. The distribution still manages the system executable and all shared libraries.

Bowser trusts a release record over HTTPS from the upstream repository on GitHub. It checks the repository, CPU, version, revision, file length, ELF header and SHA-256 digest. It checks the file again on launch and checks that the program can report its version on this machine. If these checks fail, Bowser uses the installed copy. The record depends on the security of GitHub and the upstream main branch. It has no separate signing key.

Bowser stores the new program and preference in `~/.local/share/Bowser/linux-updates/`. Turning automatic updates off stops future checks. To return to the installed copy, close Bowser and move this folder aside. A system package with an equal or newer version and revision takes precedence.

### Build a Debian package and prepare a release

On Debian 13 or Ubuntu 24.04, use a current release build for the target machine. Install `python3` and `dpkg`. Build each architecture separately.

```sh
cargo build --release --locked
python3 tools/package-linux.py
(cd target/linux && sha256sum -c *.deb.sha256)
```

Install the resulting package with `sudo apt install ./target/linux/bowser_*_amd64.deb` on x86-64 or change `amd64` to `arm64` on ARM64. It includes the launcher and declares the OCR and update dependencies.

The packaging command writes local files only. The public updater needs a published Linux asset and its matching record. A missing record makes a manual check report that the release could not be downloaded.

1. For a new build, increase the Cargo version or increase `packaging/linux/revision` for the same version. Rebuild and test the package.
2. For example, for version 0.0.43 revision 2, attach the exact `target/linux/bowser-linux-x86_64` executable to the GitHub release tagged `linux-v0.0.43-2`. The Debian package and checksum can accompany it.
3. Check the published executable against `target/linux/linux-x86_64.json`. After review, put that record at `stable/linux-x86_64.json` on the upstream `main` branch. For ARM64, replace `x86_64` with `aarch64`. Leave the Windows release record unchanged.

## Use the browser

Type an address or search in the address bar. Local matches come from bookmarks and history. Use the menu for workspaces, saved sessions, tab layout, settings, pinning and muting. Drag tabs to reorder them. Use the middle mouse button to close a tab.

| Task | Shortcut |
| --- | --- |
| Focus the address bar | Ctrl+L |
| Open the home page | Alt+Home |
| Copy the address when enabled | Ctrl+Shift+C |
| Back or forward | Alt+Left or Alt+Right |
| Reload or reload without cache | Ctrl+R or Ctrl+Shift+R |
| New tab, close tab, reopen closed tab | Ctrl+T, Ctrl+W, Ctrl+Shift+T |
| Private tab | Ctrl+Shift+P |
| New window or close window | Ctrl+N or Ctrl+Shift+W |
| Next or previous tab | Ctrl+Tab or Ctrl+Shift+Tab |
| Select a tab or the last tab | Ctrl+1 through Ctrl+8 or Ctrl+9 |
| Split two pages or return to one | Ctrl+Shift+Backslash |
| Quick Commands | Ctrl+Shift+K |
| Add or show bookmarks | Ctrl+D or Ctrl+B |
| Find in page or use reader view | Ctrl+F or Ctrl+Alt+R |
| Extract visible text | Ctrl+Shift+O |
| History, downloads, notes | Ctrl+H, Ctrl+J, Ctrl+Shift+N |
| Open a file, save a web archive, print | Ctrl+O, Ctrl+S, Ctrl+P |
| Zoom in, zoom out, reset zoom | Ctrl+Plus, Ctrl+Minus, Ctrl+0 |
| Settings | Ctrl+Comma |
| Full screen or Web Inspector | F11 or F12 |

Quick Commands searches open tabs, workspaces, commands, history and bookmarks. Type `cmd:settings` to find Settings. Choose a section in the sidebar. Use Enter or Save for text fields. Other settings save when you change them.

- **Startup and search** sets the home page, startup pages, search engine, Home button and progress indicator. **Address bar** controls local suggestions, searches in new tabs and HTTPS for typed addresses.
- **Appearance** chooses a desktop, light, dark or timed GTK theme. **Tabs and shortcuts** sets the position of the tabs, sidebar width, new tab position and copy shortcut.
- **Pages and reader** controls zoom, font size, reader style, reading time and OCR language. A saved site zoom takes precedence over the default.
- **Privacy and history** controls blocking, site exceptions, spoiler protection, signed spoiler term downloads, history retention and clearing site data. Reload existing pages after changing content filters. Regular installations can check for signed spoiler terms independently of program updates.
- **Downloads** sets the folder and save prompt. **Profiles** switches or creates profiles. **Updates** manages Linux program updates.

### Extract visible text

Open a regular web page and press Ctrl+Shift+O or choose **Extract visible text**. Bowser sends the visible page image to local Tesseract in memory. It shows the result in a separate dialog. Select **Copy all** to put it on the clipboard. No image is saved or uploaded. Private and guest pages cannot use this feature. Bowser does not scan images in the background for spoilers.

To read a different language, install its Tesseract data package, for example `tesseract-ocr-fra` for French. Reopen **Settings → Pages and reader** and select the language code. English is the default when installed. If a scan misses small text, zoom in first. A scan can take up to 20 seconds.

## Profiles and privacy

- The data root is `$XDG_DATA_HOME/Bowser` or `~/.local/share/Bowser`. Use `--data-dir /absolute/path` or `BOWSER_DATA_DIR` to override it. The flag takes priority. Use a separate location from any Windows copy of Bowser.
- `--dev` defaults to the sibling folder `Bowser-Dev`. Create named profiles in Settings. Use `--profile NAME` to launch one. The default profile uses the root itself. Named profiles use `Profiles/NAME`.
- Each profile owns its WebKit website data and cookies under `WebKit/` and its cache under `Cache/`. A second launch sends addresses to the running profile over the session bus. The last window saves the session. Restored background tabs load when selected.
- Private tabs share an ephemeral session within their window. Closing the last private page drops that session. Bowser excludes private pages from history, session files, closed tabs and local suggestions. Private downloads are disabled. Explicit actions such as saving a bookmark can still write to the profile.
- A guest window uses a temporary profile and ephemeral website storage. Guest downloads can remain on disk. Bowser removes the guest profile on exit and sweeps stale guest profiles on the next launch.
- WebKit tracking prevention is on. Bowser translates built-in blocking rules and supported rules in `filters.txt` to WebKit content filters. Private tabs use the stricter list and ignore site exceptions. Some WebView2 rules, page rewrites and downloaded lists do not apply.
- A regular foreground tab can ask for camera, microphone, location, notifications, clipboard or pointer access. Embedded content can make a request. Bowser does not save a grant as an origin rule. Guest, private and agent pages deny these requests.

## Local agent

The agent needs GTK and a display. Start it under `dbus-run-session -- xvfb-run -a` on a machine without a desktop. Use a separate absolute data directory outside both browser profiles. The default listener is `127.0.0.1:47321`. Local processes can issue commands without authentication. Use it on a trusted machine and stop it after use.

```sh
./target/release/bowser --agent --data-dir "$HOME/.local/share/Bowser-Agent"
```

In another terminal, run these commands.

```sh
./target/release/bowser --agent-call navigate --session alpha --url https://example.org
./target/release/bowser --agent-call snapshot --session alpha
./target/release/bowser --agent-call stop
```

Each agent session has its own WebKit storage under `agent-sessions/NAME`. The agent can navigate, go back, take a text snapshot, read text, fill fields, click, send keys and run page scripts. It cannot control a regular window.

## Test

Install `dbus-x11 xvfb xauth xdotool python3 desktop-file-utils` on Debian or Ubuntu. From the repository root, run the Rust suite and the browser test.

```sh
cargo test --locked --all-features
cargo build --release --locked
desktop-file-validate packaging/linux/bowser.desktop
dbus-run-session -- xvfb-run -a -s "-screen 0 1280x900x24" python3 tests/linux_smoke.py target/release/bowser
```

The desktop test uses temporary profiles and a loopback HTTP server. It checks the agent protocol and storage, a staged update and fallback, canvas OCR and clipboard output, live settings and restart, browser controls, private and guest isolation, filtering, downloads, session restore, launch handoff, multiple windows and local files. It uses X11. For a native Wayland check, run `GDK_BACKEND=wayland ./target/release/bowser --dev tests/fixtures/agent/page.html` in a Wayland session. Bookmark the page, open a second tab, close the window and check that the bookmark is still there. Real camera and microphone hardware, printing and media codecs need separate checks.

## Platform limits

Linux uses native GTK settings and two-pane split view. Windows toolbar customisation, the WebView2 extension installer, Windows password and autofill vault, encrypted profile backup, Windows import tools, translation service, RSS background refresh and the Windows performance harness are unavailable. Linux does not run the Windows release scripts. A site that requires a Chromium extension or a particular DRM system may not work in WebKitGTK.
