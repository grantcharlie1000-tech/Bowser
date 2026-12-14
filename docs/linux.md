# Bowser on Linux

Bowser uses its shared HTML and CSS interface on Linux. GTK 4 manages the windows, desktop services and file pickers. WebKitGTK 6.0 renders websites and runs each browser control in a separate trusted context. Browser data stays in a Linux profile.

## Install a Linux release

The Linux channel uses the `linux-support` branch and tags that start with `linux-v`. It has a separate updater record. Use the files for your CPU. The x86-64 build supports CachyOS, Arch Linux, Debian 13 and Ubuntu 24.04 or newer with glibc 2.39 or later.

### CachyOS and Arch Linux

On an up-to-date x86-64 system, download the `.pkg.tar.zst` and its matching `.sha256` file from the [Linux release](https://github.com/grantcharlie1000-tech/Bowser/releases/tag/linux-v0.0.43-4). Run these commands in the download directory.

```sh
sha256sum -c bowser-0.0.43-4-x86_64.pkg.tar.zst.sha256
sudo pacman -U ./bowser-0.0.43-4-x86_64.pkg.tar.zst
bowser --build-version
```

Continue only if the checksum passes. Pacman installs the browser, desktop entry, WebKitGTK and English OCR support. Use a Secret Service provider such as KWallet with Secret Service enabled or GNOME Keyring for saved passwords and cards. To update the system package, repeat these steps with the next release. This local package does not add a software repository.

### Debian and Ubuntu

For a Debian package, put the package and its matching `.deb.sha256` file in the same directory. For example, for version 0.0.43 revision 4 on x86-64, run these commands in that directory.

```sh
sha256sum -c bowser_0.0.43-4_amd64.deb.sha256
sudo apt install ./bowser_0.0.43-4_amd64.deb
bowser --build-version
```

### Portable archive

For a user install, extract the matching `.tar.gz` archive and open the extracted directory. Run `./bowser` to try it or `python3 tools/install-linux.py --binary ./bowser` to install it. The archive needs the same runtime libraries as the package. Keep the browser and your system libraries up to date.

- Install WebKitGTK 6.0, GTK 4, curl and CA certificates. For media, install the GStreamer plug-ins for the formats you use.
- Install Tesseract with at least one language pack to extract text.
- For passwords and cards, install `secret-tool` and run a Secret Service provider such as GNOME Keyring on your session bus. Unlock your keyring when prompted.
- Start Bowser from the desktop application menu or run `bowser`. Use a regular desktop account. The browser needs a display and a session bus.

## Build and run

Use a current stable Rust toolchain and a desktop session with D-Bus. The build needs the development files for WebKitGTK 6.0 version 2.42 or later. The 4.0 and 4.1 packages use GTK 3 and do not work here.

On CachyOS or Arch Linux, install `base-devel rust webkitgtk-6.0 curl ca-certificates tesseract tesseract-data-eng libsecret` with pacman.

On Debian 13 or Ubuntu 24.04, install the build dependencies.

```sh
sudo apt update
sudo apt install build-essential pkg-config libwebkitgtk-6.0-dev curl ca-certificates tesseract-ocr tesseract-ocr-eng libsecret-tools gnome-keyring
```

On Fedora, use `sudo dnf install gcc pkgconf-pkg-config webkitgtk6.0-devel curl ca-certificates tesseract tesseract-langpack-eng libsecret gnome-keyring`.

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

In an installed copy, open `bowser://settings/updates`. Choose **Check** for a manual check. To get updates in the background, turn on **Automatic updates**. It starts off. When enabled, Bowser checks immediately if a check is due. It also checks 45 seconds after startup and then once an hour. All regular profiles share this preference.

Choose **Restart** when an update is ready, or close all windows and start Bowser again. Finish or cancel downloads first. The staged update applies to your account. You do not need administrator rights.

The updater works for a regular user with Bowser in `/usr/bin`, `/usr/local/bin` or `~/.local/bin`. It skips root, development, guest, agent and custom data directory launches. The distribution still manages the system executable and all shared libraries.

Bowser trusts a release record over HTTPS from the upstream repository on GitHub. It checks the repository, CPU, version, revision, file length, ELF header and SHA-256 digest. It checks the file again on launch and requires the program to report the exact version and Linux revision on this machine. If these checks fail, Bowser uses the installed copy. The record depends on the security of GitHub and the upstream `linux-support` branch. It has no separate signing key.

Bowser stores the new program and preference in `~/.local/share/Bowser/linux-updates/`. Turning automatic updates off stops future checks. To return to the installed copy, close Bowser and move this folder aside. A system package with an equal or newer version and revision takes precedence.

### Build the Linux packages

Use Python 3.11 or later and `dpkg`. Build on the target architecture. Use a fresh output directory for each release.

```sh
cargo build --release --locked
python3 tools/package-linux.py
(cd target/linux && sha256sum -c "SHA256SUMS-linux-$(uname -m)")
```

The command checks the executable against the Cargo version and `packaging/linux/revision`. It writes a Debian package, a user-install archive, the updater executable, a JSON record and checksums under `target/linux`. See [Linux release steps](releasing-linux.md) for publication. A local build cannot make a public update available.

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
| New window | Ctrl+N |
| Close the focused split pane or the window | Ctrl+Shift+W |
| Next or previous tab | Ctrl+Tab or Ctrl+Shift+Tab |
| Select a tab or the last tab | Ctrl+1 through Ctrl+8 or Ctrl+9 |
| Split two pages or return to one | Ctrl+Shift+Backslash |
| Quick Commands | Ctrl+Shift+K |
| Add or show bookmarks | Ctrl+D or Ctrl+B |
| Find in page or use reader view | Ctrl+F or Ctrl+Alt+R |
| Make a note from selected text, or run OCR if nothing is selected | Ctrl+Shift+O |
| History, downloads, notes | Ctrl+H, Ctrl+J, Ctrl+Shift+N |
| Open a file, save a web archive, print | Ctrl+O, Ctrl+S, Ctrl+P |
| Zoom in, zoom out, reset zoom | Ctrl+Plus, Ctrl+Minus, Ctrl+0 |
| Picture in picture | Ctrl+Shift+Y |
| Profiles or Extensions | Ctrl+Shift+M or Ctrl+Shift+E |
| Fill a saved password | Ctrl+Shift+L |
| Undo tab organisation | Ctrl+Shift+Z |
| Privacy dashboard | Ctrl+Shift+Delete |
| Passwords and autofill in Settings | Ctrl+Comma |
| Full screen or Web Inspector | F11 or F12 |

Quick Commands searches open tabs, workspaces, commands, history and bookmarks. Choose **Settings** or type `bowser://settings`. Search by setting name. Open advanced settings for the full list. Direct links work in either view.

- **General** manages profiles, startup, search, imports, the download folder and the default browser. For browser imports, Bowser looks for supported Chromium profiles and Firefox bookmark backups. You can also select an exported HTML bookmarks file or a CSV password file.
- **Appearance** controls the toolbar, layout, sidebar, light and dark schedules and accents. A composited desktop can show the background through the controls and the new tab page. High contrast, a solid custom background or `BOWSER_FORCE_SOLID=1` gives an opaque surface. The compositor determines blur. Websites stay opaque.
- **Tabs** manages groups, workspaces, tiling, tab order and the start page. Drag a tab to an edge to split the view. Drag outside the strip to move a tab to another window. Use the sidebar for notes, tasks, bookmarks and pinned web apps. Each app keeps separate website data.
- **Privacy** manages tracking prevention, site rules, history, blocking lists, spoiler protection and signed term updates. **Passwords** manages saved logins, addresses, cards and password import or export.
- **Browsing** controls the address bar, page zoom, translation, reading, capture and OCR. Translation sends page text to Google Translate when requested or when you have enabled automatic translation. OCR runs on this computer.
- **Shortcuts** manages keyboard commands and chains. **System** includes efficiency mode, tab hibernation and media checks. **About** includes updates and password-protected profile backup and restore. Keep the backup password safe.
- **Downloads** shows progress and recent files. Bowser can resume a paused GET at the saved byte when the server supports byte ranges and provides a strong ETag. It starts over if it cannot verify that the file is unchanged. A paused transfer needs the browser to stay open. Downloads created by a form cannot be replayed safely.

### Extensions

Open `bowser://settings/extensions` to inspect, disable or remove extensions. Choose an unpacked folder, a signed CRX file or **Add to Bowser** on a supported store listing. Bowser checks the signature and the requested store ID before it shows a store package for review. Store availability depends on the vendor and package version. An installed Chromium browser can provide the local store compatibility version. Bowser does not launch that browser.

Install only extensions you trust. Check which sites they can read and change. Reload existing tabs after a change. An unpacked install uses a copy of the reviewed files. Editing the source folder will not change the installed copy. Review a new package to upgrade it. Extensions are off in private tabs, guest windows, web apps and the local agent.

Linux supports a subset of WebExtension APIs. This includes HTTP and HTTPS content scripts and styles, local storage, messaging, popups, options, background pages and workers, tab queries, isolated script files and block or allow rules. A worker runs while Bowser is open. WebKit does not provide an extension with a per-request debug log. Features such as native messaging, request rewriting and arbitrary Chrome APIs may be unavailable. An unsupported declaration can prevent installation.

To try the included **Bowser Shield**, choose **Install unpacked** and select `extensions/bowser-shield` in a source checkout. On a regular website use its toolbar button or Alt+Shift+S. Its settings let you add rules and turn the starter list on or off. Its exceptions apply to Shield's own rules.

### Extract visible text

On a regular web page, open **More tools** and choose **Extract visible text**. You can also press Ctrl+Shift+K and type `ocr` in Quick Commands. To assign a dedicated key, look for **Extract visible text (OCR)** in Settings under **Shortcuts**.

The default Ctrl+Shift+O shortcut runs OCR when no text is selected. With a selection, it creates a note instead.

Bowser sends the visible page image to local Tesseract in memory. It shows the result in a separate dialog. Select **Copy all** to put it on the clipboard. No image is saved or uploaded. Private and guest pages cannot use this feature. Bowser does not scan images in the background for spoilers.

To read a different language, install its Tesseract data package, for example `tesseract-ocr-fra` for French. Open `bowser://settings/pagetools` and select the language under **Text recognition language**. English is the default when installed. If a scan misses small text, zoom in first. A scan can take up to 20 seconds.

## Profiles and privacy

- The data root is `$XDG_DATA_HOME/Bowser` or `~/.local/share/Bowser`. Use `--data-dir /absolute/path` or `BOWSER_DATA_DIR` to override it. The flag takes priority. Use a separate location from any Windows copy of Bowser.
- `--dev` defaults to the sibling folder `Bowser-Dev`. Create named profiles in Settings. Use `--profile NAME` to launch one. The default profile uses the root itself. Named profiles use `Profiles/NAME`.
- Each profile owns its WebKit website data and cookies under `WebKit/` and its cache under `Cache/`. A second launch sends addresses to the running profile over the session bus. The last window saves the session. Restored background tabs load when selected.
- Private tabs share an ephemeral session within their window. Closing the last private page drops that session. Bowser excludes private pages from history, session files, closed tabs and local suggestions. Private downloads are disabled. Explicit actions such as saving a bookmark can still write to the profile.
- A guest window uses a temporary profile and ephemeral website storage. Guest downloads can remain on disk. Bowser removes the guest profile on exit and sweeps stale guest profiles on the next launch.
- The built-in blocker compiles supported tracking, advertising and cosmetic rules for WebKit. You can import lists from a local file or an HTTPS address. Private tabs use stricter blocking and ignore regular exceptions. Time-limited clearing keeps cookies with an unknown date. Choose all time to remove those too.
- A regular foreground tab can ask for camera, microphone, location, notification, clipboard or pointer access. Saved blocks apply immediately. WebKitGTK does not always identify the frame making a request. Bowser can ask for confirmation again even on an allowed site. Guest, private and agent pages deny these requests.
- Use **Back up and restore** in About to transfer a profile. Restore prompts for confirmation and can restart the affected profile. An exported passwords CSV is plain text. Delete it when you finish.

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

Run Linux benchmarks from the root of a Bowser checkout. The installed browser accepts benchmark file URLs under that checkout's `benchmarks/fixtures` directory. It rejects links that point outside the directory.

The desktop tests run in disposable profiles with a local HTTP server. On Debian or Ubuntu add the following packages to the build dependencies. Run these commands from the repository root.

```sh
sudo apt install dbus-x11 xvfb xauth xdotool xcompmgr weston x11-utils imagemagick desktop-file-utils python3-gi gir1.2-atspi-2.0 at-spi2-core tesseract-ocr-deu
cargo test --locked --all-features
cargo clippy --locked --all-features --lib -- -D warnings
cargo build --release --locked
desktop-file-validate packaging/linux/bowser.desktop
python3 tests/linux_release.py
BOWSER_TEST_COMPOSITOR=1 BOWSER_TEST_WAYLAND=1 dbus-run-session -- xvfb-run -a -s "-noreset -screen 0 1280x900x24" /usr/bin/python3 tests/linux_smoke.py target/release/bowser
BOWSER_UI=native dbus-run-session -- xvfb-run -a -s "-noreset -screen 0 1280x900x24" /usr/bin/python3 tests/linux_smoke.py target/release/bowser
```

Use the optional compositor and Wayland tests only on a dedicated Xvfb display. They start and stop their own X11 compositor and a nested Weston desktop. The Wayland test runs Bowser without `DISPLAY`. The full run checks browser controls, layouts, dragging between windows, website and app storage, downloads, extensions, private browsing, profile restore, keyring access, OCR, local agent commands, update fallback and recovery. See the test output for any checks skipped due to missing services.

To test a complete update and restart, set `BOWSER_TEST_UPGRADE` to the absolute path of another Bowser executable with the same version and a higher Linux revision. The [Linux workflow](../.github/workflows/linux.yml) builds this test file in a separate source directory. The test uses a temporary account directory and needs no public release.

For the shared interface tests, run `npm ci`, `npm run build` and `npm test` in `ui`. With Playwright and its Chromium browser available, run `BOWSER_QA_PLATFORM=linux npm run qa` there to check the Linux controls, focus, contrast and small windows. These checks use the built HTML with sample data. The desktop tests above exercise the installed browser in WebKitGTK.

## Platform differences

The default browser controls, internal pages and settings use Bowser's shared interface. The optional `BOWSER_UI=native` recovery interface has fewer controls. GTK handles file and permission dialogs. Window effects and positioning vary by window manager. WebKitGTK, GStreamer and installed codecs determine media and DRM support. A site or extension that depends on Chromium can behave differently. The Windows release and update tools are separate.
