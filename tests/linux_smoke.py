"""Run with dbus-run-session -- xvfb-run -a -s "-noreset -screen 0 1280x900x24" python3 tests/linux_smoke.py [binary]."""
import contextlib
import csv
import hashlib
import http.server
import json
import os
import platform
import re
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

BROWSER = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/bowser").resolve()
NATIVE = os.environ.get("BOWSER_UI") in {"gdi", "native"}
FIXTURES = Path(__file__).parent / "fixtures" / "agent"


class Pages(http.server.BaseHTTPRequestHandler):
    restored = threading.Event()
    trial = threading.Event()
    ranges = []

    def do_GET(self):
        page = self.path.split("?")[0]
        if page in ("/shield", "/shield-custom"):
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            path = "/ad-slot/trial.js" if page == "/shield" else "/user-trial.js"
            body = f"""<body><div data-ad-slot>Example ad</div>
                <script>
                const trial = document.createElement('script');
                trial.src = "http://localhost:" + location.port + "{path}";
                trial.onerror = () => document.title = 'Request blocked';
                trial.onload = () => document.title = 'Request allowed';
                document.body.append(trial);
                const ad = document.querySelector('[data-ad-slot]');
                setInterval(() => {{
                    if (document.title.startsWith('Request') && !document.title.includes('slot'))
                        if (getComputedStyle(ad).display === 'none') document.title += ' slot hidden';
                }}, 100);
                </script>""".encode()
        elif page in ("/ad-slot/trial.js", "/user-trial.js"):
            self.trial.set()
            self.send_response(200)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Type", "text/javascript")
            body = b"window.loadedTrial = true;"
        elif page in ("/tile1", "/tile2", "/tile3", "/tile4"):
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            body = f"""<style>body{{display:grid;place-content:center;height:100%;margin:0}}</style>
                <strong>Panel {page[-1]}</strong>
                <script>
                window.onresize = () => document.title = "Panel {page[-1]} " + innerWidth + "x" + innerHeight;
                window.onresize();
                </script>""".encode()
        elif page == "/appearance":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            body = b"""<meta name="theme-color" content="#fd305c">
              <style>
                body { background:white; color:black }
                @media (prefers-color-scheme:dark) { body { background:#222; color:#eee } }
              </style>
              <body>Appearance
              <script>
                const match = matchMedia('(prefers-color-scheme:dark)');
                function report() {
                    document.title = "Website " + (match.matches ? "dark" : "light") +
                        (getComputedStyle(document.documentElement).filter === 'none' ? " original" : " inverted");
                }
                report();
                setInterval(report, 200);
              </script>"""
        elif page == "/metadata":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            body = b"""<title>Untitled</title><meta property="og:title" content="App reference">
                <meta name="description" content="Page details">"""
        elif page == "/mailbox":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Set-Cookie", "Mailbox=AppOnly; Path=/; Max-Age=3600; HttpOnly; SameSite=Lax")
            body = b"""<h1>Inbox</h1><a href="/attachment" download>Save attachment</a>
                <article>GTA 6 ending spoiler: the hero dies in the final mission</article><script>
                localStorage.setItem("test", "App storage");
                const article = document.querySelector('article');
                const shield = '[data-sfw~=shield]';
                const ready = setInterval(() => {
                    if (!(article.closest(shield) || article.querySelector(shield))) return;
                    clearInterval(ready);
                    window.onresize = () => document.title = "(4) App width " + innerWidth;
                    window.onresize();
                }, 100);
                </script>"""
        elif page == "/context":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            body = b"""<title>Page menu</title>
              <style>body{margin:40px;font:20px sans-serif}p{margin:10px 0}
                input{width:280px;height:34px;margin-bottom:12px;display:block}</style>
              <input id="field" aria-label="Text field" oninput="document.title='Typed '+this.value">
              <input aria-label="Secret field" type="password">
              <p><a href="/other.html">A link</a></p>
              <p id="words">Selected fixture</p><p id="price">USD 250.00</p>
              <script>
              const node=document.getElementById(location.hash.slice(1));
              if(node) getSelection().selectAllChildren(node);
              </script>"""
        elif page in ("/privacy", "/check-storage"):
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            if "?" in self.path:
                self.send_header("Set-Cookie", "second=RecentCookie; Path=/; Max-Age=3600; SameSite=Lax")
            body = b"""<script>
                if (location.search) localStorage.setItem('keep', 'yes');
                const old = document.cookie.includes('test=BackupCookie');
                const recent = document.cookie.includes('second=RecentCookie');
                const saved = localStorage.getItem('keep') === 'yes';
                document.title = old && recent ? 'Old and recent' :
                    old && saved ? 'Old only with storage' :
                    !old && !recent && saved ? 'No cookies with storage' : 'Missing data';
            </script>"""
        elif page == "/cookie":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            if "?" in self.path:
                self.send_header("Set-Cookie", "test=BackupCookie; Path=/; Max-Age=3600; SameSite=Lax")
                if "session" in self.path:
                    self.send_header("Set-Cookie", "temporary=SessionOnlyCookie; Path=/; HttpOnly; SameSite=Lax")
                body = b"<title>Cookie stored</title>"
            else:
                cookies = self.headers.get("Cookie", "")
                label = "Cookie restored" if "test=BackupCookie" in cookies else "Missing cookie"
                if "temporary=SessionOnlyCookie" in cookies:
                    label += " with session"
                body = f"<title>{label}</title>".encode()
        elif page == "/login":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            body = b"""<title>Login fixture</title><style>body{margin:60px}input{width:240px;height:36px}</style>
                <form onsubmit="event.preventDefault();document.title='Submitted'">
                <input id="u" autocomplete="username" placeholder="Username" aria-label="Fixture username">
                <input id="p" type="password" autocomplete="current-password" placeholder="Password">
                <button type="submit">Sign in</button></form>
                <script>
                const bridge = window.chrome?.webview || window.webkit?.messageHandlers?.bowserForms;
                if (bridge) document.title='Unexpected privileged bridge';
                function check() {
                    if (u.value==='BowserTest' && p.value==='SyntheticSecretForFixture')
                        document.title='Filled login';
                }
                for (const field of [u,p]) field.addEventListener('input',check);
                </script>"""
        elif page == "/reading":
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            paragraphs = b"<p>" + b"An example paragraph with enough words to read. " * 12 + b"</p>"
            body = b"""<!doctype html><html lang="en"><title>Page tools ready</title>
                <link rel="alternate" type="application/rss+xml" title="Fixture feed"
                    href="https://example.invalid/news.rss">
                <a href="/page.html" onfocus="document.title='Selected first link'">First</a>
                <article><h1>Testing page tools</h1>""" + 48 * paragraphs + b"""</article>
                <script>
                const root = document.documentElement;
                new MutationObserver(() => {
                    document.title = root.dataset.bwr === 'reader' ? 'Reader active' : 'Page restored';
                }).observe(root, { attributes: true, attributeFilter: ['data-bwr'] });
                </script>"""
        elif page == "/ocr":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            body = b"""<canvas width="780" height="200"></canvas><script>
                const ctx = document.querySelector('canvas').getContext('2d');
                ctx.fillStyle = 'white'; ctx.fillRect(0, 0, 780, 200);
                ctx.font = 'bold 64px sans-serif'; ctx.fillStyle = 'black';
                ctx.fillText('ORANGE FOREST', 45, 105);
                document.addEventListener('paste', e => {
                    document.title = 'Result ' + e.clipboardData.getData('text').trim();
                });
                document.title = 'Canvas ready';
                </script>"""
        elif page == "/caption":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            body = b"""<title>A long page title must never push window controls over website content</title>
                <button style="position:fixed;top:0;left:0;width:100%;height:56px"
                    onclick="document.title='Page received click'">Click near the sidebar</button>"""
        elif page == "/zoom":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            body = b"""<script>
                function measure() { document.title = 'Width ' + window.innerWidth; }
                window.addEventListener('resize', measure);
                measure();
                </script>"""
        elif page == "/filter":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            body = b"""<script src="/bowser-blocked.js"></script><script>
                console.info('Content blocker prevented frame displaying example from loading a resource from example');
                document.title = window.tracked ? 'Loaded script' : 'Blocked script';
                </script>"""
        elif page == "/bowser-blocked.js":
            self.send_response(200)
            self.send_header("Content-Type", "application/javascript")
            body = b"window.tracked = true"
        elif page in ("/slow", "/changed", "/attachment"):
            length = 96 * 8192
            start = 0
            name = {"/slow": "slow.txt", "/changed": "changed.txt", "/attachment": "attachment.bin"}[page]
            ranged = page != "/attachment"
            if ranged:
                match = re.fullmatch(r"bytes=(\d+)-", self.headers.get("Range", ""))
                start = int(match[1]) if match else 0
                self.ranges.append(start)
            # Simulate a stale If-Range response from a server with new data.
            changed = page == "/changed" and len(self.ranges) > 1
            self.send_response(206 if start else 200)
            if ranged:
                self.send_header("Accept-Ranges", "bytes")
                self.send_header("ETag", '"second"' if changed else '"first"')
                if start:
                    self.send_header("Content-Range", f"bytes {start}-{length - 1}/{length}")
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Disposition", f'attachment; filename="{name}"')
            use_app = "Mailbox=AppOnly" in self.headers.get("Cookie", "")
            self.send_header("Content-Length", str(length - start))
            self.end_headers()
            try:
                for n in range(start // 8192, 96):
                    byte = n + 100 if changed else n
                    self.wfile.write(bytes([byte if use_app == (page == "/attachment") else 255])
                                     * (8192 - max(0, start - n * 8192)))
                    self.wfile.flush()
                    time.sleep(0.07 if page != "/changed" or not changed else 0.003)
            except ConnectionError:
                pass
            return
        elif page == "/download":
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Disposition", 'attachment; filename="bowser-test.txt"')
            body = b"downloaded"
        elif page in ("/page.html", "/other.html", "/storage"):
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            if page == "/storage":
                body = b"""<script>
                document.title = localStorage.getItem('test') || 'Empty storage';
                if (location.search) localStorage.setItem('test', location.search.slice(1));
                </script>"""
            else:
                body = (FIXTURES / page[1:]).read_bytes()
                if self.restored.is_set():
                    body = body.replace(b"Agent other", b"Restored page")
        else:
            self.send_error(404)
            return
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def until(predicate, name):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.1)
    raise AssertionError(f"Timed out waiting for {name}")


@contextlib.contextmanager
def start(*args, binary=BROWSER, env=None, cwd=None):
    proc = subprocess.Popen([binary, *args], stdout=subprocess.PIPE, text=True, env=env, cwd=cwd)
    try:
        yield proc
        assert proc.wait(timeout=10) == 0
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()


def rejects(*args):
    result = subprocess.run([BROWSER, *args], capture_output=True, timeout=10)
    assert result.returncode == 1, result
    assert not json.loads(result.stdout or result.stderr)["ok"], result


def agent_test(root, base):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = str(sock.getsockname()[1])

    def call(op, name="alpha", *args):
        data = subprocess.check_output(
            [BROWSER, "--agent-call", op, "--session", name, "--agent-port", port, *args],
            timeout=20,
        )
        reply = json.loads(data)
        assert reply["ok"], reply
        return reply

    args = ["--agent", "--agent-port", port, "--data-dir", root / "agent"]
    rejects("--agent")
    rejects(*args, "--agent-bind", "0.0.0.0")
    rejects("--agent", "--data-dir", root / "xdg" / "Bowser")
    with start(*args) as proc:
        assert json.loads(proc.stdout.readline())["event"] == "listening"
        with socket.socket() as closed:
            closed.bind(("127.0.0.1", 0))
            unavailable = f"http://127.0.0.1:{closed.getsockname()[1]}/"
            rejects("--agent-call", "navigate", "--url", unavailable, "--agent-port", port)
        (root / "agent" / "agent-sessions" / "alias").symlink_to(root, target_is_directory=True)
        rejects("--agent-call", "snapshot", "--session", "alias", "--agent-port", port)
        call("navigate", "alpha", "--url", base + "/page.html")
        page = call("snapshot")
        assert page["title"] == "Agent fixture" and "textbox" in page["tree"], page
        call("fill", "alpha", "--ref", "e1", "--text", "Ada")
        call("click", "alpha", "--ref", "e2")
        assert "saved:Ada" in call("text")["text"]
        call("press", "alpha", "--key", "Enter")
        call("navigate", "beta", "--url", base + "/other.html")
        assert not call("script", "beta", "--expression", "document.cookie")["result"]
        assert call("script", "beta", "--expression", "localStorage.getItem('agent')")["result"] is None
        call("navigate", "alpha", "--url", base + "/other.html")
        assert call("back")["url"] == base + "/page.html"
        assert call("script", "alpha", "--expression", "document.cookie")["result"] == "agent=yes"
        call("stop")
    with start(*args) as proc:
        assert json.loads(proc.stdout.readline())["event"] == "listening"
        call("navigate", "alpha", "--url", base + "/page.html")
        assert call("script", "alpha", "--expression", "localStorage.getItem('agent')")["result"] == "yes"
        call("stop")
    print("Agent commands, restart and isolated web storage passed", flush=True)


def xdo(*args, ignore_closed=False):
    # A transient window can disappear while X11 lists windows or reads
    # a title. Retry the search, never replay a key or click.
    for attempt in range(4):
        result = subprocess.run(["xdotool", *args], capture_output=True, text=True, timeout=8)
        closed = "BadWindow" in result.stderr
        if closed and ignore_closed:
            return ""
        retry = "Failed creating new xdo instance" in result.stderr or (closed and args[0] == "search")
        if not retry or attempt == 3:
            if result.returncode and not (args[0] == "search" and result.returncode == 1 and not result.stderr):
                raise AssertionError(f"xdotool {args[0]} failed: {result.stderr.strip()}")
            return result.stdout.strip()
        time.sleep(0.1)


def window(proc, title, *, chooser=False):
    def find():
        assert proc.poll() is None, f"Browser stopped with code {proc.returncode}"
        # GTK can delegate file choosers to the desktop portal on this test display.
        query = ("--name", f"^{title}$") if chooser else ("--pid", str(proc.pid))
        for wid in xdo("search", "--onlyvisible", *query).splitlines():
            if title in xdo("getwindowname", wid, ignore_closed=True):
                return wid

    wid = until(find, title)
    xdo("windowfocus", "--sync", wid)
    return wid


def key(*keys):
    xdo("key", "--delay", "70", *keys)


def accessible(name, role=None, visible=True, focused=False, value=None, bounds=False):
    # Query WebKitGTK's actual accessibility tree. The same check covers the actions'
    # accessible names, the HTML handoff and a variety of system fonts and themes.
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi, GLib
    Atspi.init()
    desktop = Atspi.get_desktop(0)
    # The same AT-SPI role is named "push button" or "button" across releases.
    role_id = None
    if role:
        role_id = Atspi.Role.PUSH_BUTTON if role == "button" else getattr(Atspi.Role, role.upper().replace(" ", "_"))

    def find(node, depth=0):
        if not node or depth > 30:
            return
        try:
            label = node.get_name() or ""
            matches = name.fullmatch(label) if isinstance(name, re.Pattern) else label == name
            if matches and (role_id is None or node.get_role() == role_id):
                if focused and not node.get_state_set().contains(Atspi.StateType.FOCUSED):
                    return
                if value is not None and Atspi.Text.get_text(node, 0, -1) != value:
                    return
                rect = node.get_extents(Atspi.CoordType.SCREEN)
                if not visible or (rect.width > 0 and rect.height > 0 and 0 <= rect.y < 755):
                    if bounds:
                        return rect.x, rect.y, rect.width, rect.height
                    return rect.x + rect.width // 2, rect.y + rect.height // 2
            for i in range(node.get_child_count()):
                pos = find(node.get_child_at_index(i), depth + 1)
                if pos:
                    return pos
        except GLib.Error:
            # Documents can go away during a search, on a page transition or at startup.
            return

    def current():
        while GLib.MainContext.default().iteration(False):
            pass
        return find(desktop)

    return until(current, name)


def press_control(name, role=None):
    x, y = accessible(name, role)
    if role in ("menu item", "combo box"):
        # Menus and filtered settings can move while WebKit finishes layout.
        time.sleep(0.2)
        x, y = accessible(name, role)
    xdo("mousemove", str(x), str(y), "click", "1")
    # Let WebKit commit keyboard focus after the pointer release.
    time.sleep(0.3)


def settings_ready():
    # WebKit can expose the field to AT-SPI before it paints the first frame.
    # Check for the search icon and placeholder in the actual window.
    x, y = accessible("Search settings", "entry")

    def painted():
        pixels = subprocess.check_output([
            "import", "-window", "root", "-crop", f"180x14+{x - 90}+{y - 7}", "-depth", "8", "gray:-",
        ], timeout=5)
        return max(pixels) - min(pixels) > 20

    until(painted, "Settings search field")


def search_settings(text):
    settings_ready()
    press_control("Search settings", "entry")
    accessible("Search settings", "entry", focused=True)
    xdo("type", "--delay", "70", text)


def visit(url):
    key("ctrl+l")
    # Bowser hands focus to a separate WebKit process.
    time.sleep(0.15)
    xdo("type", "--delay", "8", "--", url)
    key("Return")


def recovery_test(root, base):
    data = root / "Recovery"
    with start("--data-dir", data, base + "/other.html") as proc:
        window(proc, "Agent other")
        key("ctrl+shift+w")
    previous = (data / "session.txt").read_bytes()
    slot = data / "session-windows/123-456"
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        slot.mkdir(parents=True)
        (slot / "session.txt").write_bytes(previous)
        reopen = [BROWSER, "--data-dir", data, "--new-window", "--restore-window", slot.name]
        subprocess.run(reopen, check=True, timeout=10)
        window(proc, "Agent other")
        key("ctrl+shift+w")
        until(lambda: not slot.exists(), "closed secondary session")
        window(proc, "Agent fixture")
        assert subprocess.run(reopen, timeout=10, capture_output=True).returncode != 0
        key("ctrl+shift+w")
    print("Restored a saved window exactly once in an open profile", flush=True)


def diagnostics_test(root, base):
    home = root / "Bench"
    runtime = home / "temp"
    runtime.mkdir(parents=True)
    env = {**os.environ, "HOME": str(home), "XDG_DATA_HOME": str(home / "data"), "TMPDIR": str(runtime)}
    env.pop("BOWSER_DATA_DIR", None)
    log = home / "events.csv"
    profile = home / "network"
    # Use a different checkout path from the machine that compiled Bowser.
    fixture = home / "benchmarks/fixtures/light.html"
    fixture.parent.mkdir(parents=True)
    shutil.copyfile(FIXTURES.parents[2] / "benchmarks/fixtures/light.html", fixture)
    outside = home / "outside.html"
    outside.write_text("Not a benchmark")
    link = fixture.parent / "outside.html"
    link.symlink_to(outside)
    rejected = subprocess.run([BROWSER, "--benchmark-log", log, "--benchmark-url", link.as_uri()],
                              cwd=home, env=env, capture_output=True, timeout=5)
    assert rejected.returncode != 0 and not log.exists()
    other = home / "another-root"
    other.mkdir()
    (other / "benchmarks").symlink_to(home / "benchmarks", target_is_directory=True)
    rejected = subprocess.run([BROWSER, "--benchmark-log", log, "--benchmark-url", fixture.as_uri()],
                              cwd=other, env=env, capture_output=True, timeout=5)
    assert rejected.returncode != 0 and not log.exists()
    with start("--benchmark-log", log, "--benchmark-url", fixture.as_uri(),
               "--benchmark-user-data-dir", profile, "--benchmark-tracking-prevention", "strict",
               "--benchmark-memory-pressure", "on", env=env, cwd=home) as proc:
        window(proc, "BOWSER_BENCH_READY_LIGHT")
        until(lambda: "page_usable," in log.read_text(), "recorded fixture readiness")
        key("ctrl+shift+w")
    rows = list(csv.DictReader(log.read_text().splitlines()))
    names = [row["event"] for row in rows]
    assert names[0] == "process_start" and names[-1] == "process_exit", names
    assert {"window_visible", "engine_ready", "submitted", "navigation_started",
            "navigation_completed", "page_usable"}.issubset(names), names
    assert all(None not in row and None not in row.values() for row in rows)
    times = [float(row["elapsed_ms"]) for row in rows]
    assert times == sorted(times)
    assert (profile / "WebKit").is_dir()
    assert not list(runtime.glob("bowser-benchmark-data-*"))
    assert not (home / "data/Bowser").exists()

    diagnostic = home / "diagnostic.csv"
    data = home / "work"
    with start("--data-dir", data, "--diagnostic-log", diagnostic, "--diagnostic-interaction",
               "--diagnostic-detail", base + "/page.html?sensitive=never-log-this", env=env) as proc:
        window(proc, "Agent fixture")
        key("ctrl+l")
        until(lambda: "address_focus," in diagnostic.read_text(), "recorded address focus")
        key("ctrl+shift+w")
    report = diagnostic.read_text()
    assert "process_memory," in report and "never-log-this" not in report and "Agent fixture" not in report
    assert base not in report and str(data) not in report
    for flag in ("--benchmark-log", "--diagnostic-log"):
        for reserved in ("Bowser", "Bowser-Dev"):
            result = subprocess.run([BROWSER, flag, home / "bad.csv", "--data-dir",
                                     home / "data" / reserved], env=env, capture_output=True, timeout=5)
            assert result.returncode != 0 and not (home / "bad.csv").exists()
    print("Isolated benchmark, fixture timing, diagnostics, redaction and cleanup passed", flush=True)


def update_test(root, base):
    if os.geteuid() == 0 or platform.machine() not in ("x86_64", "aarch64"):
        print("Per-user updates are disabled here")
        return
    home = root / "Update home"
    home.mkdir(mode=0o700)
    installed = home / ".local/bin/bowser"
    installed.parent.mkdir(parents=True)
    installed.write_bytes(BROWSER.read_bytes())
    installed.chmod(0o700)
    profile = home / ".local/share/Bowser"
    updates = profile / "linux-updates"
    updates.mkdir(mode=0o700, parents=True)
    (profile / "settings.txt").write_text("spoiler_feed=off\n")
    env = dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(profile.parent))
    env.pop("BOWSER_DATA_DIR", None)
    candidate = os.environ.get("BOWSER_TEST_UPGRADE")
    upgrade = Path(candidate).resolve() if candidate else BROWSER
    data = upgrade.read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    staged = updates / ("bowser-" + digest)
    staged.write_bytes(data)
    staged.chmod(0o700)

    def build(binary):
        version, revision = subprocess.check_output([binary, "--build-version"], text=True).strip().split("-")
        return version, int(revision)

    version, revision = build(upgrade)
    if candidate:
        current_version, current_revision = build(installed)
        assert current_version == version and current_revision < revision, "Supply a newer Linux revision"
    pin = dict(repository="grantcharlie1000-tech/Bowser", version=version, revision=revision,
               platform="linux-" + platform.machine(), bytes=len(data), sha256=digest)
    manifest = updates / "release.json"
    if candidate and not NATIVE:
        with start(base + "/page.html", binary=installed, env=env) as proc:
            window(proc, "Agent fixture")
            subprocess.run([installed, "--new-window", base + "/other.html"], env=env,
                           check=True, timeout=10)
            window(proc, "Agent other")
            manifest.write_text(json.dumps(pin))
            window(proc, "Agent fixture")
            key("ctrl+t")
            visit("bowser://settings/updates")
            xdo("windowraise", window(proc, "Settings"))
            accessible("Restart to update")
            time.sleep(0.7)
            press_control("Restart to update")
            until(lambda: Path(f"/proc/{proc.pid}/exe").resolve() == staged, "staged update after restart")
            window(proc, "Agent other")
            key("ctrl+shift+w")
            window(proc, "Bowser")
            key("ctrl+shift+w")
    elif candidate:
        manifest.write_text(json.dumps(pin))

    def check(expected, *args):
        with start(*args, base + "/page.html", binary=installed, env=env) as proc:
            window(proc, "Agent fixture")
            actual = Path(f"/proc/{proc.pid}/exe").resolve()
            assert actual == expected, (actual, expected)
            key("ctrl+shift+w")

    if candidate:
        check(staged)
        check(installed, "--dev")
        check(installed, "--data-dir", root / "Custom")
        print("New revision activation and excluded launches passed", flush=True)
    else:
        print("Upgrade to a second build skipped. Set BOWSER_TEST_UPGRADE to test activation.", flush=True)
    # A valid digest alone must not activate a different revision of the same version.
    manifest.write_text(json.dumps(dict(pin, revision=revision + 1)))
    check(installed)
    if candidate:
        manifest.write_text(json.dumps(pin))
    staged.write_bytes(b"changed")
    check(installed)
    print("Mismatched revision and corrupt update fallback passed", flush=True)


def welcome_test(root, base):
    data = root / "First run"
    data.mkdir()
    (data / "settings.txt").write_text("bookmarks_bar=always\n")
    (data / "keybindings.txt").write_text("bowser-keys-v1\nbind\tsettings\tCtrl+Shift+Y\n")
    config = root / "config"
    chrome = config / "google-chrome" / "Default"
    chrome.mkdir(parents=True)
    page = {"type": "url", "name": "Saved on Linux", "url": base + "/page.html"}
    (chrome / "Bookmarks").write_text(json.dumps({"roots": {"bookmark_bar": {
        "type": "folder", "name": "Bookmarks", "children": [page]
    }}}))
    (chrome / "Preferences").write_text(json.dumps({"default_search_provider": {"keyword": "google.com"}}))
    env = {**os.environ, "XDG_CONFIG_HOME": str(config)}
    with start("--data-dir", data, env=env) as proc:
        window(proc, "Welcome to Bowser")
        press_control("Get started")
        accessible("Chrome")
        time.sleep(1.3)  # The browser logos move into position on the first step.
        press_control("Chrome")
        marks = data / "bookmarks-v2.txt"
        until(lambda: marks.exists() and "Saved on Linux" in marks.read_text(), "Chrome bookmark")
        until(lambda: "search_engine=google" in (data / "settings.txt").read_text(), "search preference")
        press_control("Skip setup")
        window(proc, "New tab")
        key("ctrl+shift+w")
    with start("--data-dir", data, env=env) as proc:
        window(proc, "New tab")
        press_control("Bookmarks", "combo box")
        press_control("Saved on Linux", "menu item")
        window(proc, "Agent fixture")
        key("ctrl+shift+y")
        window(proc, "Settings")
        key("ctrl+shift+w")
    print("First run, browser import, bookmarks bar and custom shortcut passed", flush=True)


def open_extension_settings(proc):
    visit("bowser://settings/extensions")
    window(proc, "Settings")
    settings_ready()


def install_folder(proc, source, pattern):
    press_control("Install unpacked…")
    chooser = window(proc, "Choose an extension folder", chooser=True)
    key("alt+Home")
    time.sleep(0.4)
    key("ctrl+l", "ctrl+a")
    # Prefix the path until typing is complete to keep GTK from completing /tmp.
    xdo("type", "--delay", "3", "--", "x" + str(source))
    key("Home", "Delete", "End")
    time.sleep(0.7)
    key("Return")
    # The GTK portal can consume Return to complete a folder with subfolders.
    # Confirm only if the original chooser still has keyboard focus.
    time.sleep(1)
    if xdo("getwindowfocus") == chooser:
        key("Return")
    review = window(proc, "Review extension")
    accessible(pattern)
    accessible("Install extension", "button")
    # GTK 4 does not report screen coordinates for native dialog buttons.
    geometry = dict(item.split("=") for item in xdo("getwindowgeometry", "--shell", review).splitlines())
    xdo("mousemove", "--window", review, str(int(geometry["WIDTH"]) - 64),
        str(int(geometry["HEIGHT"]) - 18), "click", "1")


def extension_test(root, base):
    data = root / "Extensions"
    source = root / "Page counter"
    source.mkdir()
    manifest = {
        "name": "Page counter", "version": "1.0", "manifest_version": 3,
        "permissions": ["storage", "scripting"], "action": {"default_popup": "popup.html"},
        "host_permissions": ["http://127.0.0.1/*"],
        "options_ui": {"page": "settings.html"},
        "background": {"service_worker": "worker.js", "type": "module"},
        "content_scripts": [{
            "matches": ["http://127.0.0.1/*"], "exclude_matches": ["http://127.0.0.1/other*"],
            "js": ["page.js"], "css": ["style.css"],
        }],
    }
    (source / "manifest.json").write_text(json.dumps(manifest))
    (source / "worker.js").write_text("""
        import { nextVisit } from './visits.js';
        if (typeof document !== 'undefined' || !(self instanceof WorkerGlobalScope)) {
            throw new Error('Expected a worker');
        }
        chrome.runtime.onMessage.addListener((request, sender, answer) => {
            if (sender.id !== chrome.runtime.id) throw new Error("Wrong extension");
            if (request === "visit" && sender.url.startsWith("http://127.0.0.1:")) {
                return (async () => {
                    const tab = await chrome.tabs.get(sender.tab.id);
                    if (tab.url !== sender.url || sender.frameId !== 0 || tab.incognito) throw Error('tab');
                    const tabs = await chrome.tabs.query({active: true, lastFocusedWindow: true});
                    if (tabs.length !== 1 || tabs[0].id !== tab.id) throw Error('focus');
                    const target = {tabId: tab.id, frameIds:[0]};
                    const scripts = {target, files:['inject.js']};
                    for (const denied of [{...scripts, world:'MAIN'}, {target, files:['../inject.js']}]) {
                        let blocked = false;
                        try { await chrome.scripting.executeScript(denied); } catch { blocked = true; }
                        if (!blocked) throw Error('unsafe script');
                    }
                    await chrome.scripting.executeScript(scripts);
                    if (await chrome.tabs.sendMessage(tab.id, 'check', {frameId:0}) !== 'injected') {
                        throw Error('missing script');
                    }
                    return nextVisit();
                })();
            }
            if (request === "read" && sender.url === chrome.runtime.getURL("popup.html")) {
                chrome.storage.local.get({count: 0}, answer);
                return true;
            }
        });
    """)
    (source / "visits.js").write_text("""
        export async function nextVisit() {
            const {count} = await chrome.storage.local.get({count: 0});
            await chrome.storage.local.set({count: count + 1});
            return {count};
        }
    """)
    (source / "inject.js").write_text("""
        chrome.runtime.onMessage.addListener((message, sender, reply) => {
            if (message === 'check') reply('injected');
        });
    """)
    (source / "page.js").write_text("""
        (async () => {
            if (chrome.tabs || chrome.scripting) return;
            const changed = new Promise(resolve => {
                chrome.storage.onChanged.addListener((changes, area) => {
                    if (area === "local" && changes.count) resolve(changes.count.newValue);
                });
            });
            const {count} = await chrome.runtime.sendMessage("visit");
            if (await changed !== count + 1) return;
            if (!(await chrome.storage.local.getKeys()).includes("count")) return;
            if (await chrome.storage.local.getBytesInUse("count") < 6) return;
            const el = document.createElement("h2");
            document.body.append(el);
            if (getComputedStyle(el).color === "rgb(0, 128, 0)") el.textContent = "Count " + (count + 1);
        })();
    """)
    (source / "style.css").write_text("h2 { color: green !important }")
    (source / "settings.html").write_text("<h1>Counter preferences</h1>")
    (source / "popup.html").write_text('<h1>Reading</h1><script src="popup.js"></script>')
    (source / "popup.js").write_text("""
        browser.runtime.sendMessage("read", ({count}) => {
            document.querySelector("h1").textContent = "Views so far " + count;
        });
    """)
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        open_extension_settings(proc)
        install_folder(proc, source, "http://127.0.0.1/*")
        accessible("Page counter on")
        (source / "page.js").write_text("throw new Error('unreviewed change')")
        visit(base + "/page.html")
        accessible("Count 1", "heading")
        press_control("Open Page counter")
        window(proc, "Extension — Page counter")
        accessible("Views so far 1", "heading")
        key("Escape")
        window(proc, "Agent fixture")
        visit(base + "/other.html")
        window(proc, "Agent other")
        key("ctrl+shift+p")
        visit(base + "/page.html")
        window(proc, "Private · Agent fixture")
        key("ctrl+w")
        open_extension_settings(proc)
        press_control("Open Page counter popup")
        window(proc, "Extension — Page counter")
        accessible("Views so far 1", "heading")
        key("Escape")
        window(proc, "Settings")
        press_control("Options for Page counter")
        window(proc, "Options — Page counter")
        accessible("Counter preferences", "heading")
        key("Escape")
        window(proc, "Settings")
        key("ctrl+shift+w")
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        accessible("Count 2", "heading")
        open_extension_settings(proc)
        press_control("Page counter on")
        catalog = data / "extensions-linux.json"
        until(lambda: not json.loads(catalog.read_text())["installed"][0]["enabled"], "disabled extension")
        visit(base + "/page.html")
        window(proc, "Agent fixture")
        open_extension_settings(proc)
        press_control("Page counter on")
        until(lambda: json.loads(catalog.read_text())["installed"][0]["enabled"], "enabled extension")
        press_control("Open Page counter popup")
        window(proc, "Extension — Page counter")
        accessible("Views so far 2", "heading")
        key("Escape")
        window(proc, "Settings")
        press_control("Remove Page counter")
        accessible("Confirm removing Page counter")
        key("Tab", "Return")
        until(lambda: not json.loads(catalog.read_text())["installed"], "extension removal")
        assert not list(data.glob("storage-ext-*.json"))
        key("ctrl+shift+w")
    print("Extension review, scopes, private tabs, workers, tab messaging, injection, storage and removal passed", flush=True)


def shield_test(root, base):
    data = root / "Shield"
    source = Path(__file__).resolve().parents[1] / "extensions" / "bowser-shield"
    website = base + "/shield"
    with start("--data-dir", data, website) as proc:
        window(proc, "Request allowed")
        assert Pages.trial.is_set()
        Pages.trial.clear()
        open_extension_settings(proc)
        install_folder(proc, source, "http://*/*\nhttps://*/*")
        accessible("Bowser Shield on")
        def compiled():
            file = next(data.glob("storage-ext-*.json"), None)
            status = json.loads(file.read_text()) if file else {}
            return (status.get("shield.engineMode") == "network"
                    and status.get("shield.compiled", {}).get("sourceHash")
                    and status.get("shield.cosmetic", {}).get("global"))
        until(compiled, "Shield worker and starter list")
        visit(website)
        window(proc, "Request blocked slot hidden")
        assert not Pages.trial.is_set()
        press_control("Open Bowser Shield")
        window(proc, "Extension — Bowser Shield")
        accessible("Don't filter this site", "button")
        key("Escape")
        window(proc, "Request blocked")
        xdo("mousemove", "400", "320", "click", "1")
        key("alt+shift+s")
        accessible("Don't filter this site", "button")
        key("Escape")
        open_extension_settings(proc)
        press_control("Options for Bowser Shield")
        window(proc, "Options — Bowser Shield")
        accessible("Panel shortcut")
        # Focus the editor through the keyboard, which scrolls it into view.
        press_control("Panel shortcut")
        key("Tab","Tab")
        xdo("type", "--delay", "4", "--", "block path:/user-trial.js")
        key("Tab", "Return")
        rules = next(data.glob("rules-ext-*.json"))
        until(lambda: json.loads(rules.read_text())["addRules"], "custom network rule")
        key("Escape")
        window(proc, "Settings")
        visit(base + "/shield-custom")
        window(proc, "Request blocked")
        key("ctrl+shift+w")
    with start("--data-dir", data, base + "/shield-custom") as proc:
        window(proc, "Request blocked")
        assert not Pages.trial.is_set()
        key("ctrl+shift+p")
        visit(base + "/shield-custom")
        window(proc, "Private · Request allowed")
        assert Pages.trial.is_set()
        key("ctrl+w")
        open_extension_settings(proc)
        press_control("Remove Bowser Shield")
        accessible("Confirm removing Bowser Shield")
        key("Tab", "Return")
        until(lambda: not list(data.glob("rules-ext-*.json")), "network rule removal")
        visit(website)
        window(proc, "Request allowed")
        key("ctrl+shift+w")
    print("Bowser Shield worker, popup, shortcut, filters, private tabs and restart passed", flush=True)


def privacy_test(root, base):
    def open_privacy(proc):
        key("ctrl+shift+Delete")
        window(proc, "Privacy")
        accessible("Privacy dashboard", "heading")
        time.sleep(0.6)
        xdo("mousemove", "580", "512", "click", "--repeat", "9", "5")
        time.sleep(0.4)

    data = root / "Privacy"
    dates = data / "WebKit/cookie-dates"
    history = data / "history.txt"
    with start("--data-dir", data, base + "/cookie?set") as proc:
        window(proc, "Cookie stored")
        until(lambda: dates.is_file() and dates.stat().st_size == 80, "dated cookie")
        key("ctrl+shift+w")
    index = bytearray(dates.read_bytes())
    assert index[:8] == b"BWDATES1"
    for raw in (b"BackupCookie", b"127.0.0.1", b"test"):
        assert raw not in index
    # This fixture represents a cookie unchanged since last week.
    index[40:48] = (int(time.time()) - 7 * 86400).to_bytes(8, "little")
    dates.write_bytes(index)
    with start("--data-dir", data, base + "/privacy?new") as proc:
        window(proc, "Old and recent")
        until(lambda: dates.stat().st_size == 120, "old and new cookie times")
        until(lambda: history.exists() and "/privacy?new" in history.read_text(), "history entry")
        open_privacy(proc)
        for name in ("History", "Storage", "Cache"):
            press_control(name, "toggle button")
        press_control("Delete cookies from the past day")
        press_control("Cancel")
        assert dates.stat().st_size == 120
        press_control("Delete cookies from the past day")
        press_control("Confirm: Delete cookies from the past day")
        until(lambda: dates.stat().st_size == 80, "recent cookie removal")
        assert dates.read_bytes()[40:] == index[40:]
        assert "/privacy?new" in history.read_text()
        key("Escape")
        window(proc, "Old and recent")
        # A prefix of /privacy?new could complete from history and set the cookie again.
        visit(base + "/check-storage")
        window(proc, "Old only with storage")
        open_privacy(proc)
        press_control("Delete browsing data from", "combo box")
        key("End", "Return")
        for name in ("Storage", "Cache"):
            press_control(name, "toggle button")
        press_control("Delete history and cookies")
        press_control("Confirm: Delete history and cookies")
        until(lambda: dates.stat().st_size == 40, "all cookie dates cleared")
        until(lambda: not history.exists() or "/privacy?new" not in history.read_text(), "clear history")
        key("Escape")
        window(proc, "Old only with storage")
        key("ctrl+r")
        window(proc, "No cookies with storage")
        key("ctrl+shift+w")
    print("Privacy dashboard cancellation, date ranges, full deletion and storage retention passed", flush=True)


def backup_round_trip(home, data, base, env):
    backup = home / "fixture.backup"
    password = "FixtureBackup912"

    def controls(proc):
        visit("bowser://settings/about")
        window(proc, "Settings")
        press_control("More About settings")
        xdo("mousemove", "850", "595", "click", "--repeat", "9", "5")
        accessible("Backup password")
        time.sleep(0.5)

    def file_name():
        time.sleep(0.5)
        key("ctrl+l", "ctrl+a")
        xdo("type", "--delay", "5", "--", "x" + str(backup))
        key("Home", "Delete", "End")
        time.sleep(0.7)
        key("Return")

    with start("--data-dir", data, base + "/cookie?set&session", env=env) as proc:
        window(proc, "Cookie stored")
        controls(proc)
        for label in ("Password", "Repeat password"):
            press_control(label)
            xdo("type", "--delay", "30", "--", password)
        press_control("Export browsing data", "button")
        window(proc, "Export encrypted backup", chooser=True)
        file_name()
        until(lambda: backup.exists() and backup.stat().st_size > 100, "encrypted export")
        cipher = backup.read_bytes()
        assert cipher.startswith(b"BWSRBAK1")
        for value in (password.encode(), b"BowserTest", b"SyntheticSecretForFixture", b"BackupCookie", b"SessionOnlyCookie"):
            assert value not in cipher
        key("ctrl+shift+w")

    root = home / "Import"
    destination = root / "Profiles" / "Test"
    destination.mkdir(parents=True)
    with start("--data-dir", root, "--profile", "Test", base + "/page.html", env=env) as proc:
        window(proc, "Agent fixture")
        controls(proc)
        press_control("Backup password")
        xdo("type", "--delay", "30", "--", password)
        press_control("Import browsing data", "button")
        window(proc, "Restore encrypted backup", chooser=True)
        file_name()
        prompt = window(proc, "Restore this backup?")
        accessible("Restore and restart", "button")
        g = dict(pair.split("=") for pair in xdo("getwindowgeometry", "--shell", prompt).splitlines())
        xdo("mousemove", "--window", prompt, str(int(g["WIDTH"]) - 80), str(int(g["HEIGHT"]) - 20), "click", "1")
        until(lambda: (destination / "Passwords.dat").is_file(), "new vault")
        until(lambda: (destination / "history.txt").is_file() and not (destination / "restore-pending").exists(),
              "automatic restart in the named profile")
        assert "/cookie?set" in (destination / "history.txt").read_text()
        assert not (root / "Passwords.dat").exists()
        window(proc, "Bowser")
        time.sleep(1.5)
        visit(base + "/cookie")
        window(proc, "Cookie restored with session")
        key("ctrl+shift+w")
    with start("--data-dir", root, "--profile", "Test", base + "/cookie", env=env) as proc:
        wid = window(proc, "Cookie restored")
        assert "with session" not in xdo("getwindowname", wid)
        key("ctrl+shift+w")
    print("Encrypted backup, named profile restart, password import and cookie lifetimes passed", flush=True)


def vault_test(root, base):
    # Run a private Secret Service. Never use the desktop's own keyring.
    if not all(shutil.which(tool) for tool in ("secret-tool", "gnome-keyring-daemon", "dbus-daemon")):
        print("Skipping the vault check without GNOME Keyring and libsecret-tools", flush=True)
        return
    home = root / "Keyring"
    runtime = home / "run"
    runtime.mkdir(mode=0o700, parents=True)
    env = {**os.environ, "HOME": str(home), "XDG_RUNTIME_DIR": str(runtime),
           "XDG_DATA_HOME": str(home / "data"), "XDG_CONFIG_HOME": str(home / "config"),
           "XDG_CACHE_HOME": str(home / "cache")}
    # The test driver can already be connected to AT-SPI. Keep the same
    # accessibility bus when the keyring switches to a private session bus.
    from gi.repository import Gio
    session = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    env["AT_SPI_BUS_ADDRESS"] = session.call_sync(
        "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus", "GetAddress",
        None, None, Gio.DBusCallFlags.NONE, 5000, None,
    ).unpack()[0]
    for key_name in ("GNOME_KEYRING_CONTROL", "DBUS_SESSION_BUS_ADDRESS", "DBUS_STARTER_ADDRESS"):
        env.pop(key_name, None)
    bus = subprocess.Popen(
        ["dbus-daemon", "--session", "--nofork", "--print-address=1"], stdout=subprocess.PIPE,
        text=True, env=env,
    )
    try:
        address = bus.stdout.readline().strip()
        assert address.startswith("unix:"), "private D-Bus did not start"
        env["DBUS_SESSION_BUS_ADDRESS"] = address
        subprocess.run(["gnome-keyring-daemon", "--unlock", "--components=secrets"],
                       input=b"disposable test keyring\n", stdout=subprocess.DEVNULL, env=env,
                       check=True, timeout=10)
        # Check the isolated Secret Service before driving the password editor.
        subprocess.run(["secret-tool", "store", "--label=Bowser test", "test", "ready"],
                       input=b"ready", env=env, check=True, timeout=10)
        assert subprocess.check_output(["secret-tool", "lookup", "test", "ready"],
                                       env=env, timeout=10) == b"ready"
        data = home / "Bowser"
        origin = base.replace("127.0.0.1", "localhost")
        with start("--data-dir", data, base + "/page.html", env=env) as proc:
            window(proc, "Agent fixture")
            visit("bowser://settings/passwords")
            window(proc, "Settings")
            accessible("Add a password", "button")
            time.sleep(0.5)
            press_control("Add a password", "button")
            # The editor focuses the website field on its first frame. Follow
            # the tab order so changes in the strength meter cannot move a click.
            accessible(re.compile(r"Website(?: https://example\.com)?"), "entry", focused=True)
            xdo("type", "--delay", "30", "--", origin)
            key("Tab")
            accessible("Username or email", focused=True)
            xdo("type", "--delay", "30", "BowserTest")
            key("Tab")
            accessible("Password", focused=True)
            xdo("type", "--delay", "30", "SyntheticSecretForFixture")
            press_control("Save password", "button")
            vault = data / "Passwords.dat"
            until(lambda: vault.exists() and vault.stat().st_size > 40, "encrypted vault")
            cipher = vault.read_bytes()
            assert b"BowserTest" not in cipher and b"SyntheticSecretForFixture" not in cipher
            assert cipher.startswith(b"BWSRLNX1")
            key("ctrl+shift+w")
        with start("--data-dir", data, base + "/page.html", env=env) as proc:
            window(proc, "Agent fixture")
            visit("bowser://settings/appearance")
            window(proc, "Settings")
            search_settings("autofill")
            press_control("Open passwords and autofill", "button")
            accessible("Copy username", "button")
            key("ctrl+shift+w")
        with start("--data-dir", data, origin + "/login", env=env) as proc:
            window(proc, "Login fixture")
            # Open the real in-field chooser through its supported keyboard
            # gesture; its overlay position varies with WebKit and chrome size.
            press_control("Fixture username", "entry")
            accessible("Fixture username", "entry", focused=True)
            key("Down")
            accessible("BowserTest", "button", visible=False)
            key("Return")
            window(proc, "Filled login")
            key("ctrl+shift+w")
        print("Secret Service encryption and password fill after restart passed", flush=True)
        backup_round_trip(home, data, base, env)
    finally:
        bus.terminate()
        bus.wait(timeout=8)


def check_show_in_folder(file):
    # Handle FileManager1 on the test session bus. Do not open a real desktop folder.
    from gi.repository import Gio, GLib
    service = "org.freedesktop.FileManager1"
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    def call(method, args):
        return bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus",
                             "org.freedesktop.DBus", method, args, None,
                             Gio.DBusCallFlags.NONE, 3000, None)
    if call("RequestName", GLib.Variant("(su)", (service, 4))).unpack()[0] != 1:
        print("Skipping file selection check on a bus with an active file manager", flush=True)
        return
    selected = []
    def show(_bus, _sender, _path, _interface, _method, args, reply):
        selected.extend(args.unpack()[0])
        reply.return_value(None)
    interface = Gio.DBusNodeInfo.new_for_xml("""
        <node><interface name="org.freedesktop.FileManager1">
          <method name="ShowItems"><arg type="as" direction="in"/><arg type="s" direction="in"/></method>
        </interface></node>""")
    registration = bus.register_object("/org/freedesktop/FileManager1", interface.interfaces[0], show)
    try:
        press_control("Show in folder " + file.name)
        def received():
            GLib.MainContext.default().iteration(False)
            return selected
        until(received, "file manager selection")
        assert selected == [file.as_uri()], selected
    finally:
        bus.unregister_object(registration)
        call("ReleaseName", GLib.Variant("(s)", (service,)))


def downloads_test(root, base):
    data = root / "Transfers"
    data.mkdir()
    downloads = data / "Files"
    downloads.mkdir()
    prefs = data / "settings.txt"
    prefs.write_text(f"download_dir={downloads}\n")
    history = data / "downloads.txt"
    file = downloads / "slow.txt"
    Pages.ranges.clear()
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        accessible("Menu", "combo box")
        visit(base + "/slow")
        accessible("Pause slow.txt")
        # A passive progress bubble must leave keyboard shortcuts available.
        key("ctrl+l")
        key("Escape")
        press_control(re.compile(r"Downloads, 1 download in progress.*"), "combo box")
        press_control("Pause slow.txt")
        until(lambda: "\tpaused\t" in history.read_text(), "paused state")
        assert not file.exists()
        file.write_bytes(b"keep this file")
        press_control("Resume slow.txt")
        time.sleep(0.5)
        assert file.read_bytes() == b"keep this file" and "\tpaused\t" in history.read_text()
        file.rename(downloads / "mine.txt")
        press_control("Resume slow.txt")
        accessible("Pause slow.txt")
        time.sleep(0.6)
        press_control("Pause slow.txt")
        until(lambda: "\tpaused\t" in history.read_text(), "second paused state")
        assert not file.exists()
        press_control("Resume slow.txt")
        until(lambda: "\tdone\t" in history.read_text(), "completed transfer")
        assert len(Pages.ranges) == 3 and 0 < Pages.ranges[1] < Pages.ranges[2], Pages.ranges
        assert file.read_bytes() == b"".join(bytes([i]) * 8192 for i in range(96))
        assert history.read_text().count(base + "/slow") == 1
        press_control("Full download history Ctrl+J")
        window(proc, "Downloads")
        accessible("Remove from list slow.txt")
        time.sleep(0.55)
        check_show_in_folder(file)
        key("ctrl+shift+w")
    Pages.ranges.clear()
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        accessible("Menu", "combo box")
        visit(base + "/changed")
        accessible("Pause changed.txt")
        time.sleep(0.6)
        press_control("Pause changed.txt")
        press_control("Resume changed.txt")
        until(lambda: history.read_text().count("\tdone\t") == 2, "replacement download")
        assert len(Pages.ranges) == 3 and Pages.ranges[1] > 0 and Pages.ranges[2] == 0, Pages.ranges
        assert (downloads / "changed.txt").read_bytes() == b"".join(bytes([i + 100]) * 8192 for i in range(96))
        assert not list(downloads.glob(".bowser-*"))
        # A click inside the bubble must not swallow the close-window shortcut.
        key("ctrl+shift+w")
    print("Download progress, range resume, collision, entity changes and history passed", flush=True)


def bookmark_details_test(root, base):
    for fetch in (True, False):
        data = root / f"Bookmark-{fetch}"
        data.mkdir()
        (data / "settings.txt").write_text(f"bm_fetch_metadata={str(fetch).lower()}\n")
        with start("--data-dir", data, base + "/metadata") as proc:
            window(proc, "Untitled")
            key("ctrl+d")
            window(proc, "Bookmark")
            key("Escape")
            marks = data / "bookmarks-v2.txt"
            until(lambda: marks.is_file() and "/metadata" in marks.read_text(), "new bookmark")
            assert ("App reference" in marks.read_text()) == fetch
            details = data / "bookmark-extras.txt"
            assert (details.exists() and "Page details" in details.read_text()) == fetch
            key("ctrl+shift+w")
    print("Bookmark title and description preference passed", flush=True)


def app_test(root, base):
    data = root / "Panels"
    data.mkdir()
    downloads = data / "Files"
    downloads.mkdir()
    (data / "settings.txt").write_text(f"download_dir={downloads}\n")
    history = data / "downloads.txt"
    (data / "sidebar.txt").write_text(
        f"bowser-sidebar-v1\nitem\tapps\tapps\t1\napp\t1\tMailbox\t{base}/mailbox\t-\t0\n"
    )
    prefs = data / "panel_prefs.txt"

    def launch(proc, muted=False):
        wid = window(proc, "Panel 1")
        # Menu must be usable as soon as WebKit exposes it to AT-SPI.
        x, y = accessible("Menu", "combo box")
        xdo("mousemove", str(x), str(y), "click", "1")
        press_control("Web apps", "menu item")
        press_control("Mailbox", "menu item")
        accessible("Mailbox (4)" + (" · Muted" if muted else ""), "label")
        accessible(re.compile(r"\(4\) App width \d+"), "document web")
        return wid

    with start("--data-dir", data, base + "/tile1") as proc:
        wid = launch(proc)
        key("ctrl+plus")
        until(lambda: prefs.exists() and "zoom=110" in prefs.read_text(), "panel zoom")
        # GTK exposes zero screen coordinates for native controls under Xvfb.
        # The default dock is on the left and 340 px wide. Anchor its
        # header to the actual viewport edge instead of the old toolbar height.
        _, top, _, _ = accessible(re.compile(r"Panel 1 \d+x\d+"), "document web", bounds=True)
        xdo("mousemove", "286", str(top + 20), "click", "1")
        press_control("Mute app", "menu item")
        until(lambda: "muted=true" in prefs.read_text(), "panel mute")
        drag(342, 246, 75, 0)
        until(lambda: "width=" in prefs.read_text(), "dragged panel width")
        width = int(re.search(r"width=(\d+)", prefs.read_text())[1])
        assert 402 <= width <= 422, width
        key("ctrl+shift+p")
        window(proc, "Private")
        key("ctrl+w")
        window(proc, "Panel 1")
        until(lambda: "Panel 1 1150x" in xdo("getwindowname", wid), "app closed on private tab")
        key("ctrl+shift+w")
    with start("--data-dir", data, base + "/tile1") as proc:
        wid = launch(proc, True)
        until(lambda: f"Panel 1 {1150 - width}x" in xdo("getwindowname", wid), "saved panel size")
        press_control("Save attachment", "link")
        press_control("Cancel attachment.bin")
        until(lambda: "\tcancelled\t" in history.read_text(), "app download cancellation")
        assert "\tapp=1" in history.read_text()
        key("Escape")
        press_control("Inbox", "heading")
        key("Escape")
        until(lambda: "Panel 1 1150x" in xdo("getwindowname", wid), "panel dismissed")
        visit(base + "/storage")
        window(proc, "Empty storage")
        key("ctrl+shift+w")
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        key("ctrl+j")
        window(proc, "Downloads")
        accessible("Retry attachment.bin")
        time.sleep(0.6)
        press_control("Retry attachment.bin")
        # Wait for the new transfer row to replace the first result and settle.
        accessible("Pause attachment.bin")
        time.sleep(0.55)
        press_control("Pause attachment.bin")
        until(lambda: "\tpaused\t" in history.read_text(), "app download paused")
        press_control("Resume attachment.bin")
        until(lambda: "\tdone\t" in history.read_text(), "app download complete")
        assert (downloads / "attachment.bin").read_bytes() == b"".join(bytes([i]) * 8192 for i in range(96))
        key("ctrl+shift+w")
    print("Pinned app controls, storage isolation and app downloads across restart passed", flush=True)


def cycling_test(root, base):
    for mru in [True, False]:
        data = root / f"Cycle-{mru}"
        data.mkdir()
        (data / "settings.txt").write_text(f"ctrl_tab_mru={str(mru).lower()}\n")
        with start("--data-dir", data, base + "/tile1") as proc:
            window(proc, "Panel 1")
            for n in (2, 3):
                key("ctrl+t")
                visit(base + f"/tile{n}")
                window(proc, f"Panel {n}")
            key("ctrl+1")
            window(proc, "Panel 1")
            key("ctrl+Tab")
            window(proc, "Panel 3" if mru else "Panel 2")
            key("ctrl+Tab")
            window(proc, "Panel 1" if mru else "Panel 3")
            key("ctrl+shift+Tab")
            window(proc, "Panel 3" if mru else "Panel 2")
            key("ctrl+w", "ctrl+w", "ctrl+shift+w")
    print("Recent and sequential tab switching passed", flush=True)


def context_test(root, base):
    data = root / "Page menu"
    data.mkdir()
    (data / "notes.txt").write_text("bowser-notes-v1\n1\tReport\tHappy Monday\n")

    def menu(name):
        x, y = accessible(name)
        xdo("mousemove", str(x), str(y), "click", "3")
        time.sleep(0.45)

    with start("--data-dir", data, base + "/context") as proc:
        window(proc, "Page menu")
        menu("Text field")
        key("Right", "Down", "Return")
        window(proc, "Typed Happy Monday")
        menu("A link")
        key("Down", "Down", "Return")
        window(proc, "Private · Agent other")
        key("ctrl+w")
        window(proc, "Typed Happy Monday")
        menu("A link")
        key("Down", "Return")
        window(proc, "Agent other")
        accessible("Text field")
        key("ctrl+w")
        window(proc, "Typed Happy Monday")
        key("ctrl+shift+w")
    print("Right-click note insertion, private link and split view passed", flush=True)


def saved_sessions_test(root, base):
    data = root / "Saved sessions"
    data.mkdir()
    (data / "keybindings.txt").write_text(
        "bowser-keys-v1\nbind\tsave-all-session\tCtrl+Alt+8\nbind\topen-session\tCtrl+Alt+9\n"
    )
    saved = data / "sessions.txt"
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        key("ctrl+t")
        visit(base + "/other.html")
        window(proc, "Agent other")
        key("ctrl+shift+p")
        visit(base + "/page.html?private")
        window(proc, "Private · Agent fixture")
        key("ctrl+2")
        window(proc, "Agent other")
        key("ctrl+alt+8")
        accessible("Save tabs as session", "text")
        xdo("type", "--delay", "35", "Research")
        key("Return")
        until(lambda: saved.is_file() and "Research" in saved.read_text(), "named session")
        text = saved.read_text()
        assert "/page.html" in text and "/other.html" in text and "private" not in text
        window(proc, "Agent other")
        key("ctrl+w")
        key("ctrl+1")
        window(proc, "Agent fixture")
        key("ctrl+alt+9")
        press_control("Research (2)", "menu item")
        window(proc, "Agent other")
        key("ctrl+shift+w")
    print("Save all tabs, private exclusion and direct session picker passed", flush=True)


def dismiss_ocr(proc, action):
    dialog = window(proc, "Extracted text")
    key(action)
    # GTK finishes the button animation before closing the modal dialog.
    until(lambda: dialog not in xdo("search", "--onlyvisible", "--pid", str(proc.pid)).splitlines(),
          "OCR dialog to close")
    window(proc, "Canvas ready")


def language_test(root, base):
    data = root / "Language"
    selected = data / "ocr-language.txt"
    packs = subprocess.check_output(["tesseract", "--list-langs"], text=True).splitlines()
    choices = [("e", "n", "eng")]
    if "deu" in packs:
        choices.insert(0, ("g", "e", "deu"))
    for first, second, code in choices:
        with start("--data-dir", data, base + "/page.html") as proc:
            window(proc, "Agent fixture")
            visit("bowser://settings/pagetools")
            window(proc, "Settings")
            search_settings("ocr")
            press_control("Text recognition language", "combo box")
            key(first, second, "Return")
            until(lambda: selected.is_file() and selected.read_text() == code, "saved OCR language")
            key("ctrl+shift+w")
    print("Installed OCR language selection passed", flush=True)

    keys = data / "keybindings.txt"
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        visit("bowser://settings/keyboard")
        window(proc, "Settings")
        settings_ready()
        press_control("Edit shortcuts", "button")
        press_control("Filter shortcuts")
        xdo("type", "--delay", "60", "ocr")
        press_control("Change the shortcut of Extract visible text (OCR)", "button")
        accessible("Cancel", "button")
        key("ctrl+shift+8")
        until(lambda: keys.exists() and "bind\tocr\tCtrl+Shift+8" in keys.read_text(), "saved OCR shortcut")
        key("Escape", "ctrl+shift+w")

    with start("--data-dir", data, base + "/ocr") as proc:
        window(proc, "Canvas ready")
        accessible("Address and search bar", "entry")
        key("ctrl+shift+k")
        accessible("Command palette")
        xdo("type", "--delay", "60", "ocr")
        key("Return")
        dismiss_ocr(proc, "Escape")
        key("ctrl+shift+8")
        dismiss_ocr(proc, "Return")
        key("ctrl+v")
        window(proc, "Result ORANGE FOREST")
        key("ctrl+shift+w")
    print("Quick Commands and a dedicated OCR shortcut passed", flush=True)


def wayland_test(root, base):
    # A nested desktop lets the test send input without giving the browser
    # access to X11. A kiosk shell forces full screen and hides the controls.
    if os.environ.get("BOWSER_TEST_WAYLAND") != "1":
        return
    data = root / "Wayland"
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime))
    display = "wayland-bowser"
    trace = root / "weston.log"
    with trace.open("w") as log:
        weston = subprocess.Popen([
            "weston", "--backend=x11", "--renderer=pixman", "--width=1200", "--height=800",
            "--no-config", f"--socket={display}",
        ], env=dict(env, WAYLAND_DEBUG="server"), stderr=log)
    try:
        until(lambda: (runtime / display).is_socket(), "Wayland socket")
        env.update(WAYLAND_DISPLAY=display, GDK_BACKEND="wayland")
        env.pop("DISPLAY", None)
        session = data / "session.txt"
        with start("--data-dir", data, base + "/page.html", env=env):
            until(lambda: session.exists() and "Agent fixture" in session.read_text(), "Wayland page")
            # Check the main window before opening any dialogs.
            assert 'set_app_id("bowser")' in trace.read_text(errors="replace"), "Wrong Wayland launcher ID"
            outer = until(lambda: xdo("search", "--onlyvisible", "--class", "^weston"), "Weston desktop")
            xdo("windowfocus", "--sync", outer.splitlines()[0])
            key("ctrl+d")
            accessible("Done", visible=False)
            key("Escape")
            time.sleep(0.3)
            key("ctrl+t")
            visit(base + "/other.html")
            until(lambda: "Agent other" in session.read_text(), "second Wayland tab")
            key("ctrl+shift+w")
        assert "Agent fixture" in (data / "bookmarks-v2.txt").read_text()
        assert "Agent other" in session.read_text() and "Agent fixture" in session.read_text()
    finally:
        weston.terminate()
        weston.wait(timeout=10)
    print("Wayland browser controls, bookmarks, navigation and session saving passed", flush=True)


def compositor_test(root, base):
    # Run only on a dedicated Xvfb display. The test owns its compositor.
    if os.environ.get("BOWSER_TEST_COMPOSITOR") != "1":
        return

    def pixel(x, y):
        return subprocess.check_output([
            "import", "-window", "root", "-crop", f"1x1+{x}+{y}", "-depth", "8", "rgb:-",
        ])

    def toolbar_sample(wid):
        # Sample the caption background, not an icon or a fixed desktop
        # coordinate that can land outside a restored window.
        g = dict(line.split("=") for line in xdo("getwindowgeometry", "--shell", wid).splitlines())
        x, y = int(g["X"]), int(g["Y"])
        width = int(g["WIDTH"])
        pixels = subprocess.check_output([
            "import", "-window", "root", "-crop",
            f"64x12+{x + width - 85}+{y + 10}", "-depth", "8", "rgb:-",
        ])
        assert len(pixels) == 64 * 12 * 3, (g, len(pixels))
        return tuple(sorted(pixels[channel::3])[64 * 12 // 2] for channel in range(3))

    def expect_toolbar(wid, translucent, name):
        recent = []
        def matches():
            r, g, b = toolbar_sample(wid)
            recent[:] = [(r, g, b)]
            if translucent:
                return r > 225 and 170 < g < 215 and 170 < b < 215
            return min(r, g, b) > 230
        try:
            until(matches, name)
        except AssertionError as error:
            raise AssertionError(f"{error}: caption background RGB {recent}") from error

    def compositor():
        return subprocess.Popen(["xcompmgr", "-n"])

    def terminate(proc):
        proc.terminate()
        proc.wait(timeout=5)

    data = root / "Compositor"
    data.mkdir()
    (data / "settings.txt").write_text("theme_schedule=none\ntheme_look=light\n")
    env = dict(os.environ, BOWSER_FORCE_SOLID="0")
    behind = subprocess.Popen(["xmessage", "-geometry", "1240x840+0+0",
                               "-xrm", "*background:#ef0000", "Background"])
    manager = None
    try:
        until(lambda: pixel(1224, 50) == bytes((239, 0, 0)), "test background")
        with start("--data-dir", data, base + "/page.html", env=env) as proc:
            wid = window(proc, "Agent fixture")
            accessible("Address and search bar")
            expect_toolbar(wid, False, "solid toolbar without a compositor")
            manager = compositor()
            expect_toolbar(wid, True, "translucent toolbar")
            assert min(pixel(1012, 551)) > 250, "Websites must stay opaque"
            terminate(manager)
            expect_toolbar(wid, False, "solid fallback after losing the compositor")
            manager = compositor()
            expect_toolbar(wid, True, "translucent toolbar after compositor restart")
            key("ctrl+shift+w")
        env["BOWSER_FORCE_SOLID"] = "1"
        with start("--data-dir", data, base + "/page.html", env=env) as proc:
            wid = window(proc, "Agent fixture")
            accessible("Address and search bar")
            expect_toolbar(wid, False, "forced solid toolbar")
            key("ctrl+shift+w")
    finally:
        if manager:
            terminate(manager)
        terminate(behind)
    print("Desktop transparency, compositor restart, opaque websites and solid fallback passed", flush=True)


def appearance_test(root, base):
    def toolbar():
        return subprocess.check_output([
            "import", "-window", "root", "-crop", "1x1+1031+18", "-depth", "8", "rgb:-",
        ])

    def colour(dark, red):
        r, g, b = toolbar()
        return (g < 120 if dark else g > 160) and (r - g > 20 if red else r - g < 15)

    for chrome, website in (("light", "dark"), ("dark", "light")):
        data = root / ("Theme-" + chrome)
        data.mkdir()
        (data / "settings.txt").write_text(
            f"theme_schedule=none\ntheme_look={chrome}\nwebsite_appearance={website}\n"
            f"private_theme={website}\ntheme_colouring=unified\ntheme_accent=#2584cc\ntheme_accent_page=true\n"
        )
        with start("--data-dir", data, base + "/appearance") as proc:
            title = f"Website {website} original"
            window(proc, title)
            until(lambda: colour(chrome == "dark", True), "toolbar tinted by theme-color")
            key("ctrl+shift+p")
            window(proc, "Private")
            until(lambda: colour(website == "dark", False), "private colour without the regular accent")
            key("ctrl+w")
            window(proc, title)
            until(lambda: colour(chrome == "dark", True), "regular tab colour restored")
            visit(base + "/page.html")
            window(proc, "Agent fixture")
            until(lambda: colour(chrome == "dark", False), "old page accent removed")
            key("ctrl+shift+w")
        with (data / "settings.txt").open("a") as f:
            f.write("force_dark_websites=true\n")
        with start("--data-dir", data, base + "/appearance") as proc:
            effect = "original" if website == "dark" else "inverted"
            window(proc, f"Website {website} {effect}")
            time.sleep(0.6)
            window(proc, f"Website {website} {effect}")
            key("ctrl+shift+w")
    print("Independent website and browser themes, dark mode, private preference and page accents passed", flush=True)


def settings_test(root, base):
    data = root / "Preferences"
    data.mkdir()
    settings = data / "settings.txt"
    settings.write_text(f"homepage={base}/zoom\nstartup=homepage\ntab_layout=vertical-right\nsidebar_width=210\n")
    with start("--data-dir", data) as proc:
        wid = window(proc, "Width ")
        width = int(xdo("getwindowname", wid).split()[1])
        key("ctrl+t")
        visit("bowser://settings/pagetools" if NATIVE else "bowser://settings/appearance")
        window(proc, "Settings")
        if NATIVE:
            key("ctrl+a", "0", "Return")
            assert "default_zoom=0" not in settings.read_text()
        else:
            search_settings("zoom")
            press_control("Default zoom")
        key("ctrl+a", "1", "5", "0", "Return", "Tab")
        until(lambda: "default_zoom=150" in settings.read_text(), "saved default zoom")
        key("ctrl+w")
        window(proc, "Width ")
        until(lambda: int(xdo("getwindowname", wid).split()[1]) < width * 0.75, "live zoom")
        visit(base + "/page.html")
        window(proc, "Agent fixture")
        key("alt+Home")
        window(proc, "Width ")
        key("ctrl+shift+w")
    with start("--data-dir", data) as proc:
        wid = window(proc, "Width ")
        assert int(xdo("getwindowname", wid).split()[1]) < width * 0.75
        key("ctrl+shift+w")
    print("Startup page, home shortcut, zoom validation, live changes and restart passed", flush=True)


def reading_test(root, base):
    data = root / "PageTools"
    shots = data / "My pictures"
    data.mkdir()
    (data / "settings.txt").write_text(
        f"pt_capture_dir={shots}\npt_capture_name={{mode}}\npt_spatial_nav=true\n"
    )
    (data / "keybindings.txt").write_text(
        "bowser-keys-v1\nbind\tcapture-full-note\tCtrl+Shift+U\n"
        "bind\tcapture-selection\tCtrl+Shift+G\nbind\tfeeds\tCtrl+Shift+Y\n"
    )

    def size(name):
        path = shots / (name + ".png")
        until(lambda: path.exists() and path.stat().st_size >= 24, str(path))
        with path.open("rb") as stream:
            header = stream.read(24)
        assert header.startswith(b"\x89PNG\r\n\x1a\n")
        return int.from_bytes(header[16:20], "big"), int.from_bytes(header[20:24], "big")

    with start("--data-dir", data, base + "/reading") as proc:
        main = window(proc, "Page tools ready")
        time.sleep(0.8)
        key("shift+Down")
        window(proc, "Selected first link")
        key("ctrl+alt+r")
        window(proc, "Reader active")
        time.sleep(0.25)
        key("Escape")
        window(proc, "Page restored")
        key("ctrl+shift+s")
        width, height = size("visible")
        assert width > 400 and height > 200
        time.sleep(0.3)
        key("ctrl+shift+u")
        assert size("full")[1] > 2 * height
        notes = data / "notes.txt"
        until(lambda: notes.exists() and (shots / "full.png").as_uri() in notes.read_text(), "capture note")
        key("ctrl+shift+g")
        time.sleep(0.25)
        drag(472, 415, -252, -175)
        assert size("selection") == (252, 175)
        if not NATIVE:
            key("ctrl+shift+y")
            window(proc, "Feeds")
            accessible("This page offers a feed", "heading")
            key("Escape")
            xdo("windowfocus", "--sync", main)
        key("ctrl+shift+w")
    print("Spatial navigation, Reader, capture, Notes and feed discovery passed")


def drag(x, y, dx, dy):
    xdo("mousemove", str(x), str(y))
    time.sleep(0.15)
    xdo("mousedown", "1")
    try:
        for step in range(1, 11):
            xdo("mousemove", str(x + round(dx * step / 10)), str(y + round(dy * step / 10)))
            time.sleep(0.04)
    finally:
        xdo("mouseup", "1")


def hover_test(root, base):
    data = root / "Tab groups"
    data.mkdir()
    session = data / "session.txt"
    session.write_text(
        f"bowser-session 2\nactive 0\ntab\t0\t{base}/tile1\tPanel 1\ngroup\t1\n"
        f"tab\t0\t{base}/tile2\tPanel 2\ngroup\t1\ntabgroup\t1\t2\t0\tColour pages\n"
    )
    with start("--data-dir", data) as proc:
        window(proc, "Panel 1 ")
        x, y = accessible("Colour pages", "button")
        xdo("mousemove", str(x), str(y))
        press_control("Group name", "entry")
        key("ctrl+a")
        xdo("type", "--delay", "15", "--", "Sample group")
        press_control("Blue", "toggle button")
        press_control("Panel 2", "list item")
        window(proc, "Panel 2 ")
        # Memory cards deliberately appear only for inactive tabs.
        xdo("mousemove", "500", "350")
        time.sleep(0.3)
        x, y = accessible(re.compile("Panel 1 .*"), "page tab")
        xdo("mousemove", str(x), str(y))
        accessible(re.compile(r"Web process memory [0-9.]+ [MG]B"))
        key("alt+F4")
    assert "tabgroup\t1\t5\t0\tSample group" in session.read_text()
    assert not list(data.glob("WebProcess-*")), "Web process library still present after shutdown"
    with start("--data-dir", data) as proc:
        window(proc, "Panel 2 ")
        accessible("Sample group", "button")
        key("alt+F4")
    assert not list(data.glob("WebProcess-*"))
    print("Tab group editor, colour, member selection, process memory and cleanup passed", flush=True)


def autohide_test(root, base):
    data = root / "Toolbar layout"
    data.mkdir()
    prefs = data / "settings.txt"
    (data / "import-offer.txt").write_text("answered\n")

    def size():
        result = re.match(r"Panel [1-4] (\d+)x(\d+)", xdo("getwindowname", wid))
        return tuple(map(int, result.groups())) if result else (0, 0)

    with start("--data-dir", data, base + "/tile1") as proc:
        wid = window(proc, "Panel 1 ")
        accessible("Address and search bar", "entry")
        time.sleep(0.4)
        w, h = size()
        xdo("mousemove", "500", "340")
        key("ctrl+F11")
        until(lambda: size()[1] > h + 65 and "frameless=true" in prefs.read_text(), "hide chrome")
        large = size()
        xdo("mousemove", "240", "3")
        time.sleep(0.55)
        press_control("Address and search bar", "entry")
        assert size() == large
        xdo("mousemove", "500", "340")
        key("ctrl+a")
        xdo("type", "--delay", "3", "--", base + "/tile2")
        key("Return")
        window(proc, "Panel 2 ")
        time.sleep(0.9)
        assert size() == large
        visit(base + "/tile3")
        window(proc, "Panel 3 ")
        assert size() == large
        key("ctrl+F11")
        until(lambda: size() == (w, h) and "frameless=false" in prefs.read_text(), "pin chrome")
        key("ctrl+shift+w")
    print("Toolbar auto-hide, edge reveal, keyboard focus and stable document size passed")


def presets_test(root, base):
    data = root / "Layout presets"
    prefs = data / "settings.txt"
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        visit("bowser://settings/appearance")
        window(proc, "Settings")
        settings_ready()
        press_control("Classic", "radio button")
        until(lambda: prefs.exists() and "tab_layout=tabs-top" in prefs.read_text(), "Classic layout")
        assert "layout_saved=tabs=horizontal," in prefs.read_text()
        key("ctrl+shift+w")
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        visit("bowser://settings/appearance")
        window(proc, "Settings")
        settings_ready()
        press_control("Saved", "radio button")
        until(lambda: "tab_layout=horizontal" in prefs.read_text(), "restored toolbar above tabs")
        key("ctrl+shift+w")
    print("Layout presets preserve the starting layout across restarts", flush=True)


def settings_address_test(root, base):
    with start("--data-dir", root / "Settings links", base + "/page.html") as proc:
        window(proc, "Agent fixture")
        accessible("Address and search bar", "entry")
        key("ctrl+comma")
        window(proc, "Settings")
        settings_ready()
        accessible("Address and search bar", "entry", value="bowser://settings/passwords")
        press_control("General", "button")
        accessible("Address and search bar", "entry", value="bowser://settings/profile")
        press_control("Appearance", "button")
        accessible("Address and search bar", "entry", value="bowser://settings/appearance")
        key("ctrl+shift+w")
    print("Settings shortcut and address changes between sections passed", flush=True)


def caption_test(root, base):
    for side, title, edge, close in (("vertical", "false", 215, 166), ("vertical-right", "true", 945, 1136)):
        data = root / f"Caption {side}"
        data.mkdir()
        (data / "settings.txt").write_text(
            f"tab_layout={side}\nsidebar_width=180\nsidebar_collapsed=false\nshow_title_bar={title}\n"
        )
        with start("--data-dir", data, base + "/caption") as proc:
            window(proc, "A long page title")
            until(lambda: accessible("Address and search bar", "entry")[1] > 50, "vertical toolbar")
            until(lambda: accessible("Click near the sidebar", "button")[1] < 50, "page beside the toolbar")
            xdo("mousemove", str(edge), "24", "click", "1")
            window(proc, "Page received click")
            xdo("mousemove", str(close), "24", "click", "1")
    print("Page and window buttons with narrow left and right sidebars passed", flush=True)

    for layout in ("horizontal", "tabs-top", "single-row"):
        data = root / f"Compact caption {layout}"
        data.mkdir()
        (data / "settings.txt").write_text(f"tab_layout={layout}\n")
        (data / "import-offer.txt").write_text("answered\n")
        with start("--data-dir", data, base + "/caption") as proc:
            wid = window(proc, "A long page title")
            address_y = accessible("Address and search bar", "entry")[1]
            tab_y = accessible(re.compile("A long page title.*"), "page tab")[1]
            page_y = accessible("Click near the sidebar", "button")[1]
            if layout == "single-row":
                assert abs(address_y - tab_y) < 12, (layout, address_y, tab_y)
            else:
                delta = tab_y - address_y if layout == "horizontal" else address_y - tab_y
                assert 24 <= delta <= 37, (layout, address_y, tab_y)
            assert 20 <= page_y - max(address_y, tab_y) <= 52, (layout, page_y, address_y, tab_y)
            width = int(re.search(r"^WIDTH=(\d+)$", xdo("getwindowgeometry", "--shell", wid), re.M)[1])
            xdo("mousemove", "--window", wid, str(width - 16), "17", "click", "1")
            until(lambda: proc.poll() is not None, f"close button in {layout}")
    print("Compact horizontal rows and window buttons passed", flush=True)


def layout_test(root, base):
    data = root / "Compact sidebar"
    data.mkdir()
    prefs = data / "settings.txt"
    prefs.write_text("tab_layout=vertical-right\nsidebar_collapsed=true\nsidebar_width=246\n")
    (data / "import-offer.txt").write_text("answered\n")

    def width():
        match = re.match(r"Panel 1 (\d+)x", xdo("getwindowname", wid))
        return int(match[1]) if match else 0

    with start("--data-dir", data, base + "/tile1") as proc:
        wid = window(proc, "Panel 1 ")
        full = until(width, "full page width")
        xdo("mousemove", "1156", "340")
        accessible("Keep the sidebar open")
        time.sleep(0.35)
        assert width() == full
        press_control("Keep the sidebar open")
        until(lambda: width() == full - 246, "pin vertical tabs and toolbar")
        assert "sidebar_collapsed=false" in prefs.read_text()
        x, y = accessible("Address and search bar", "entry")
        assert x > 870 and 50 < y < 150
        press_control("Hide the sidebar until the pointer reaches the edge")
        until(lambda: width() == full, "unpin vertical tabs")
        xdo("mousemove", "520", "422")
        visit(base + "/tile2")
        window(proc, "Panel 2 ")
        key("ctrl+shift+w")
    prefs.write_text("tab_layout=single-row\n")
    with start("--data-dir", data, base + "/tile1") as proc:
        wid = window(proc, "Panel 1 ")
        def aligned():
            entry = accessible("Address and search bar", "entry")
            tab = accessible(re.compile("Panel 1 .*"), "page tab")
            return abs(entry[1] - tab[1]) < 12 and entry[0] < tab[0]

        until(aligned, "toolbar and tabs on the same row after the HTML controls load")
        xdo("windowsize", wid, "735", "640")
        until(lambda: 600 < width() < 735, "resize single row")
        visit(base + "/tile2")
        window(proc, "Panel 2 ")
        key("ctrl+shift+w")
    print("Compact and pinned sidebar, single row and window resize passed", flush=True)


def tiling_test(root, base):
    data = root / "Pane restore"
    data.mkdir()
    (data / "settings.txt").write_text("tabs_tile_titles=true\ntabs_tile_tight=true\n")
    (data / "import-offer.txt").write_text("answered\n")
    session = data / "session.txt"

    def saved():
        if session.exists():
            return next((line.split() for line in session.read_text().splitlines() if line.startswith("split ")), None)

    def dimensions():
        # A restored tab can briefly report its saved title, then its URL,
        # then the live page size after WebKit commits the navigation.
        size = re.match(r"Panel [1-4] (\d+)x(\d+)", xdo("getwindowname", wid))
        return tuple(map(int, size.groups())) if size else (float("nan"), float("nan"))

    with start("--data-dir", data, base + "/tile1") as proc:
        wid = window(proc, "Panel 1 ")
        key("ctrl+shift+backslash")
        accessible("Search tabs or enter an address")
        xdo("type", "--delay", "8", "--", base + "/tile2")
        key("Return")
        window(proc, "Panel 2 ")
        until(lambda: dimensions()[0] < 700 and saved(), "address in split view")
        key("ctrl+t")
        window(proc, "New tab")
        key("ctrl+1")
        window(proc, "Panel 1 ")
        until(lambda: dimensions()[0] < 700, "return to a split")
        key("ctrl+shift+backslash")
        until(lambda: dimensions()[0] > 900, "untile")
        # Hold a second tab over the right edge. WebKitGTK emits a synthetic
        # buttonless move inside the strip before the real pointer-up.
        tab_x, tab_y = accessible(re.compile("Panel 2 .*"), "page tab")
        drag(tab_x, tab_y, 1065 - tab_x, 435 - tab_y)
        window(proc, "Panel 2 ")
        until(lambda: dimensions()[0] < 700, "split by dropping a tab")
        key("ctrl+shift+backslash")
        until(lambda: dimensions()[0] > 900, "separate dropped panes")
        key("ctrl+3")
        window(proc, "New tab")
        visit(base + "/tile3")
        window(proc, "Panel 3 ")
        key("ctrl+t")
        visit(base + "/tile4")
        window(proc, "Panel 4 ")
        _, page_top, _, page_height = accessible(re.compile(r"Panel 4 \d+x\d+"), "document web", bounds=True)
        key("ctrl+F7")
        until(lambda: dimensions()[0] < 700 and dimensions()[1] < 420, "grid")
        # Window height includes the toolbar. Each tile also has a title bar.
        first_w, first_h = dimensions()
        drag(first_w, 220, -100, 0)
        until(lambda: dimensions()[0] < first_w - 70, "resize columns")
        drag(190, page_top + page_height // 2, 0, 80)
        until(lambda: dimensions()[1] > first_h + 60, "resize rows")
        key("ctrl+shift+Right", "ctrl+shift+Down")
        window(proc, "Panel 3 ")
        size = dimensions()
        key("alt+F4")
    split = saved()
    assert split and len(split) == 10 and 37 < int(split[4]) < 45 and 57 < int(split[8]) < 67, split
    with start("--data-dir", data) as proc:
        wid = window(proc, "Panel 3 ")
        until(lambda: all(abs(a - b) < 9 for a, b in zip(dimensions(), size)), "restored divider positions")
        key("ctrl+w")
        window(proc, "Panel 1 ")
        until(lambda: dimensions()[1] > 540, "three panes")
        key("ctrl+w")
        window(proc, "Panel 4 ")
        until(lambda: dimensions()[0] > 900, "two rows")
        key("ctrl+w")
        window(proc, "Panel 2 ")
        until(lambda: dimensions()[1] > 540, "one page")
        key("alt+F4")
    assert not saved()
    print("Split chooser, grid, divider resize, keyboard focus and session restore passed", flush=True)


def transfer_test(root, base):
    data = root / "Window transfer"
    data.mkdir()
    (data / "import-offer.txt").write_text("answered\n")

    def drag(x):
        tab_x, y = accessible(re.compile("Panel 1 .*"), "page tab")
        xdo("mousemove", str(tab_x), str(y), "mousedown", "1")
        for i, j in [(tab_x + 6, y), (tab_x + 16, y + 11), (tab_x + 44, y + 38),
                     (320, 200), (486, 283), (732, 380), (x, 346)]:
            xdo("mousemove", str(i), str(j))
            time.sleep(0.10)
        # A held tab stays with the pointer, even when held still outside the window.
        time.sleep(0.45)
        xdo("mouseup", "1")

    def tabs():
        return [s for s in (data / "session.txt").read_text().splitlines() if s.startswith("tab\t")]

    with start("--data-dir", data, base + "/tile1") as proc:
        original = window(proc, "Panel 1 ")
        key("ctrl+t")
        visit(base + "/tile2")
        window(proc, "Panel 2 ")
        accessible(re.compile("Panel 1 .*"), "page tab")
        time.sleep(0.35)
        drag(1210)
        detached = window(proc, "Panel 1 ")
        assert detached != original
        until(lambda: len(tabs()) == 1 and "/tile2" in tabs()[0], "moved tab left its old window")
        xdo("windowsize", detached, "655", "650")
        time.sleep(0.7)
        drag(860)
        until(lambda: "Panel 1 " in xdo("getwindowname", original), "transfer back to another window")
        until(lambda: len(tabs()) == 2 and any("/tile1" in t for t in tabs()), "session for transferred tab")
        window(proc, "Panel 1 ")
        key("ctrl+shift+w")
    print("Tab drag to new and existing windows passed", flush=True)


def desktop_test(root, base):
    data = root / "Profile with spaces"
    data.mkdir()
    downloads = root / "downloads"
    (data / "settings.txt").write_text(f"download_dir={downloads}\nblocker_enabled=true\nblocker_level=ads\n")
    (data / "filters.txt").write_text("/bowser-blocked.js\n")
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        key("ctrl+d")
        if not NATIVE:
            window(proc, "Bookmark")
            accessible("Done")
            key("Escape")
            window(proc, "Agent fixture")
        key("ctrl+t")
        visit(base + "/other.html")
        window(proc, "Agent other")
        if not NATIVE:
            key("ctrl+shift+backslash")
            accessible("Search tabs or enter an address")
            key("Return")
        else:
            key("ctrl+shift+backslash", "ctrl+1")
        window(proc, "Agent fixture")
        key("ctrl+shift+backslash", "ctrl+2")
        window(proc, "Agent other")
        key("ctrl+w")
        window(proc, "Agent fixture")
        visit(base + "/ocr")
        window(proc, "Canvas ready")
        key("ctrl+shift+o")
        dismiss_ocr(proc, "Return")
        key("ctrl+v")
        window(proc, "Result ORANGE FOREST")
        print("Local OCR and explicit copy passed", flush=True)
        stats = data / "privacy-stats.txt"

        def blocked(n):
            return stats.exists() and f"total {n}" in stats.read_text().splitlines()

        visit(base + "/filter")
        window(proc, "Blocked script")
        until(lambda: blocked(1), "one real block and no website console messages")
        for enabled, title in (("false", "Loaded script"), ("true", "Blocked script")):
            visit("bowser://settings/privacy")
            window(proc, "Settings")
            if NATIVE:
                key("space")
            else:
                press_control("Ads" if enabled == "true" else "None", "radio button")
            until(lambda: f"blocker_enabled={enabled}" in (data / "settings.txt").read_text(), "blocking setting")
            visit(base + "/filter")
            window(proc, title)
            until(lambda: blocked(2 if enabled == "true" else 1), "accurate blocker count")
        assert "host 127.0.0.1 2" in stats.read_text() and "bowser-blocked" not in stats.read_text()
        key("ctrl+shift+p")
        visit(base + "/filter")
        window(proc, "Private · Blocked script")
        key("ctrl+w")
        window(proc, "Blocked script")
        assert blocked(2)
        print("Content blocking, filter refresh, accurate counts and private exclusion passed", flush=True)
        visit(base + "/storage?normal")
        window(proc, "Empty storage")
        key("ctrl+shift+p")
        visit(base + "/storage?private-secret")
        window(proc, "Private · Empty storage")
        key("ctrl+shift+p")
        visit(base + "/storage")
        window(proc, "Private · private-secret")
        key("ctrl+w", "ctrl+w", "ctrl+shift+p")
        visit(base + "/storage")
        window(proc, "Private · Empty storage")
        key("ctrl+w")
        visit(base + "/storage")
        window(proc, "normal")
        visit(base + "/download")
        until(lambda: (downloads / "bowser-test.txt").is_file(), "download")
        assert (downloads / "bowser-test.txt").read_bytes() == b"downloaded"
        subprocess.run([BROWSER, "--data-dir", data, base + "/other.html"], check=True, timeout=8)
        window(proc, "Agent other")
        key("ctrl+shift+k")
        if NATIVE:
            window(proc, "Quick Commands")
        else:
            accessible("Command palette")
        xdo("type", "--delay", "25", "cmd:settings")
        key("Return")
        window(proc, "Settings")
        key("ctrl+w", "ctrl+h")
        window(proc, "History")
        key("ctrl+w", "ctrl+shift+w")
    for name in ("session.txt", "history.txt", "workspaces.txt"):
        contents = (data / name).read_text()
        assert "private-secret" not in contents, contents
    assert "/other.html" in (data / "session.txt").read_text()
    assert "Agent fixture" in (data / "bookmarks-v2.txt").read_text()
    assert "bowser-test.txt" in (data / "downloads.txt").read_text()
    assert not (data / "running.lock").exists()
    assert "Agent fixture" in (data / "history.txt").read_text()
    Pages.restored.set()
    with start("--data-dir", data) as proc:
        first = window(proc, "Restored page")
        key("ctrl+n")
        window(proc, "New tab")
        visit(base + "/page.html")
        second = window(proc, "Agent fixture")
        assert first != second
        xdo("windowfocus", "--sync", first)
        key("ctrl+shift+w")
        window(proc, "Agent fixture")
        key("ctrl+shift+w")
    assert "/page.html" in (data / "session.txt").read_text()
    with start("--data-dir", data, "--guest", base + "/storage") as proc:
        window(proc, "Empty storage")
        key("ctrl+shift+w")
    assert not list((data / "Guest").glob("*"))
    with start("--dev", FIXTURES / "page.html") as proc:
        window(proc, "Agent fixture")
        key("ctrl+shift+w")
    assert (root / "xdg" / "Bowser-Dev").is_dir()
    print("Browsing, tab isolation, handoff, download, bookmarks, history and restore passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp, http.server.ThreadingHTTPServer(("127.0.0.1", 0), Pages) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        os.environ["XDG_DATA_HOME"] = str(Path(temp) / "xdg")
        url = f"http://127.0.0.1:{server.server_port}"
        agent_test(Path(temp), url)
        recovery_test(Path(temp), url)
        diagnostics_test(Path(temp), url)
        update_test(Path(temp), url)
        if not NATIVE:
            welcome_test(Path(temp), url)
            wayland_test(Path(temp), url)
            compositor_test(Path(temp), url)
            caption_test(Path(temp), url)
            appearance_test(Path(temp), url)
            privacy_test(Path(temp), url)
            vault_test(Path(temp), url)
            downloads_test(Path(temp), url)
            bookmark_details_test(Path(temp), url)
            app_test(Path(temp), url)
            cycling_test(Path(temp), url)
            context_test(Path(temp), url)
            saved_sessions_test(Path(temp), url)
            language_test(Path(temp), url)
            extension_test(Path(temp), url)
            shield_test(Path(temp), url)
            hover_test(Path(temp), url)
            autohide_test(Path(temp), url)
            presets_test(Path(temp), url)
            settings_address_test(Path(temp), url)
            layout_test(Path(temp), url)
            tiling_test(Path(temp), url)
            transfer_test(Path(temp), url)
        settings_test(Path(temp), url)
        reading_test(Path(temp), url)
        desktop_test(Path(temp), url)
        server.shutdown()
