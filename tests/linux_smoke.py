"""Run with dbus-run-session -- xvfb-run -a python3 tests/linux_smoke.py [binary]."""
import contextlib
import http.server
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time

BROWSER = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/bowser").resolve()
FIXTURES = Path(__file__).parent / "fixtures" / "agent"


class Pages(http.server.BaseHTTPRequestHandler):
    restored = threading.Event()

    def do_GET(self):
        page = self.path.split("?")[0]
        if page == "/filter":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            body = b"""<script src="/bowser-blocked.js"></script><script>
                document.title = window.tracked ? 'Failed' : 'Blocked script';
                </script>"""
        elif page == "/bowser-blocked.js":
            self.send_response(200)
            self.send_header("Content-Type", "application/javascript")
            body = b"window.tracked = true"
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
def start(*args):
    proc = subprocess.Popen([BROWSER, *args], stdout=subprocess.PIPE, text=True)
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


def xdo(*args):
    return subprocess.run(["xdotool", *args], stdout=subprocess.PIPE, text=True, timeout=8).stdout.strip()


def window(proc, title):
    def find():
        assert proc.poll() is None, f"Browser stopped with code {proc.returncode}"
        for wid in xdo("search", "--onlyvisible", "--pid", str(proc.pid)).splitlines():
            if title in xdo("getwindowname", wid):
                return wid

    wid = until(find, title)
    xdo("windowfocus", "--sync", wid)
    return wid


def key(*keys):
    xdo("key", "--delay", "70", *keys)


def visit(url):
    key("ctrl+l")
    xdo("type", "--delay", "3", "--", url)
    key("Return")


def desktop_test(root, base):
    data = root / "Profile with spaces"
    data.mkdir()
    downloads = root / "downloads"
    (data / "settings.txt").write_text(f"download_dir={downloads}\nblocker_enabled=true\nblocker_level=ads\n")
    (data / "filters.txt").write_text("/bowser-blocked.js\n")
    with start("--data-dir", data, base + "/page.html") as proc:
        window(proc, "Agent fixture")
        key("ctrl+d", "ctrl+t")
        visit(base + "/other.html")
        window(proc, "Agent other")
        key("ctrl+shift+backslash", "ctrl+1")
        window(proc, "Agent fixture")
        key("ctrl+shift+backslash", "ctrl+2")
        window(proc, "Agent other")
        key("ctrl+w")
        window(proc, "Agent fixture")
        visit(base + "/filter")
        window(proc, "Blocked script")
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
        window(proc, "Quick Commands")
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
        desktop_test(Path(temp), url)
        server.shutdown()
