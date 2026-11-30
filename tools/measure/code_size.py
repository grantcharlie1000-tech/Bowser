"""Count Bowser's production and test code at a Git revision or in the working tree.

Usage: python -I tools/measure/code_size.py [--rev REV] [--json]

Rust production code is the module graph reached from src/lib.rs, src/main.rs and build.rs, minus
every item whose `cfg` is false for a shipping Windows build (`test` is false, `windows` is true,
features are unknown and kept). Each count is reported as source lines that hold at least one
non-comment token (SLOC) and as tokens. Tokens do not change when code is reformatted, so they
are the primary measure. Comments and blank lines count for neither.
"""

import argparse
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


class Source:
    def __init__(self, rev):
        self.rev = rev
        if rev:
            out = git("ls-tree", "-r", "--name-only", rev)
            self.files = set(out.splitlines())
        else:
            out = git("ls-files", "--cached", "--others", "--exclude-standard")
            self.files = {f for f in out.splitlines() if os.path.exists(os.path.join(ROOT, f))}

    def exists(self, path):
        return path in self.files

    def read(self, path):
        if self.rev:
            data = subprocess.run(["git", "show", f"{self.rev}:{path}"], cwd=ROOT,
                                  capture_output=True, check=True).stdout
        else:
            with open(os.path.join(ROOT, path), "rb") as f:
                data = f.read()
        return data.decode("utf-8", errors="replace").replace("\r\n", "\n")


def git(*args):
    return subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True,
                          check=True).stdout


# ---------------------------------------------------------------- Rust lexer

IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*|r#[A-Za-z_][A-Za-z0-9_]*")
NUMBER = re.compile(r"[0-9][0-9A-Za-z_]*(\.[0-9][0-9A-Za-z_]*)?([eE][+-]?[0-9_]+)?")


def rust_tokens(text):
    """Returns (kind, text, first_line, last_line) for every token; comments are dropped."""
    toks = []
    i, n, line = 0, len(text), 1

    def add(kind, start, end):
        nonlocal line
        s = text[start:end]
        toks.append((kind, s, line, line + s.count("\n")))
        line += s.count("\n")

    while i < n:
        c = text[i]
        if c == "\n":
            line += 1
            i += 1
        elif c in " \t\r\f\v﻿":
            i += 1
        elif text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j
        elif text.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif text.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            line += text.count("\n", i, j)
            i = j
        else:
            m = re.match(r'(b|c)?r(#*)"', text[i:i + 300])
            if m:
                hashes = m.group(2)
                end = text.find('"' + hashes, i + m.end())
                end = n if end < 0 else end + 1 + len(hashes)
                add("str", i, end)
                i = end
                continue
            if c == '"' or (c in "bc" and text.startswith('"', i + 1)):
                j = i + (2 if c != '"' else 1)
                while j < n and text[j] != '"':
                    j += 2 if text[j] == "\\" else 1
                add("str", i, j + 1)
                i = j + 1
                continue
            if c == "'" or (c == "b" and text.startswith("'", i + 1)):
                j = i + (2 if c == "b" else 1)
                if j < n and text[j] == "\\":
                    k = j + 2
                    while k < n and text[k] != "'":
                        k += 1
                    add("char", i, k + 1)
                    i = k + 1
                    continue
                if j + 1 < n and text[j + 1] == "'" and text[j] != "'":
                    add("char", i, j + 2)
                    i = j + 2
                    continue
                if c == "'":
                    m = IDENT.match(text, j)
                    end = m.end() if m else j
                    add("lifetime", i, end)
                    i = end
                    continue
            m = IDENT.match(text, i)
            if m:
                add("ident", i, m.end())
                i = m.end()
                continue
            m = NUMBER.match(text, i)
            if m:
                add("num", i, m.end())
                i = m.end()
                continue
            add("punct", i, i + 1)
            i += 1
    return toks


# ---------------------------------------------------------------- cfg evaluation

def eval_cfg(toks):
    """Evaluates a cfg predicate token list. Returns True, False or None (unknown)."""
    pos = 0

    def pred():
        nonlocal pos
        name = toks[pos][1]
        pos += 1
        if pos < len(toks) and toks[pos][1] == "(":
            pos += 1
            args = []
            while toks[pos][1] != ")":
                args.append(pred())
                if toks[pos][1] == ",":
                    pos += 1
            pos += 1
            if name == "all":
                return False if False in args else (True if all(a is True for a in args) else None)
            if name == "any":
                return True if True in args else (False if all(a is False for a in args) else None)
            if name == "not":
                return None if args[0] is None else not args[0]
            return None
        if pos < len(toks) and toks[pos][1] == "=":
            value = toks[pos + 1][1].strip('"')
            pos += 2
            if name in ("target_os", "target_family"):
                return value == "windows"
            if name == "target_arch":
                return value == "x86_64"
            if name == "target_pointer_width":
                return value == "64"
            return None
        if name == "test" or name == "miri":
            return False
        if name == "windows":
            return True
        if name == "unix":
            return False
        return None

    try:
        return pred()
    except (IndexError, KeyError):
        return None


KEYWORD_SEMI = {"use", "type", "static", "let", "extern"}
KEYWORD_ITEM = {"fn", "impl", "mod", "trait", "enum", "struct", "union", "unsafe", "async",
                "macro_rules", "const"}


def match_close(toks, i):
    """Index of the bracket that closes toks[i]."""
    pairs = {"(": ")", "[": "]", "{": "}"}
    depth = 0
    for j in range(i, len(toks)):
        t = toks[j][1]
        if toks[j][0] == "punct":
            if t in pairs:
                depth += 1
            elif t in (")", "]", "}"):
                depth -= 1
                if depth == 0:
                    return j
    return len(toks) - 1


def item_end(toks, i):
    """Index of the last token of the item, statement, field or arm that starts at toks[i]."""
    j = i
    while j < len(toks) and toks[j][1] in ("pub", "crate", "default"):
        if toks[j][1] == "pub" and j + 1 < len(toks) and toks[j + 1][1] == "(":
            j = match_close(toks, j + 1)
        j += 1
    head = toks[j][1] if j < len(toks) else ""
    if head == "const" and j + 1 < len(toks) and toks[j + 1][1] in ("fn", "unsafe", "async"):
        head = "fn"
    if head == "extern" and j + 1 < len(toks) and toks[j + 1][1] in ("crate",):
        head = "use"
    kind = "semi" if head in KEYWORD_SEMI or head == "const" else (
        "item" if head in KEYWORD_ITEM or head == "extern" else "other")
    k = j
    while k < len(toks):
        t = toks[k]
        if t[0] == "punct":
            if t[1] in "([{":
                close = match_close(toks, k)
                if t[1] == "{" and kind == "item":
                    return close
                k = close + 1
                continue
            if t[1] in ")]}":
                return k - 1
            if t[1] == ";":
                return k
            if t[1] == "," and kind == "other":
                return k
        k += 1
    return len(toks) - 1


# ---------------------------------------------------------------- module graph

class RustCount:
    def __init__(self, src):
        self.src = src
        self.files = {}  # path -> {"prod": set(lines), "test": set(lines), prod_tokens, test_tokens}

    def visit(self, path, production):
        if path in self.files or not self.src.exists(path):
            return
        text = self.src.read(path)
        toks = rust_tokens(text)
        info = {"production": production, "prod_lines": set(), "test_lines": set(),
                "prod_tokens": 0, "test_tokens": 0}
        self.files[path] = info
        excluded = [not production] * len(toks)
        base = os.path.dirname(path)
        stem = os.path.splitext(os.path.basename(path))[0]
        mod_rs = stem in ("mod", "lib", "main") or path == "build.rs"
        mod_dir = base if mod_rs else f"{base}/{stem}"
        inline = []  # stack of (name, close index)
        attrs = []
        test_until = -1  # tokens up to this index belong to an item that is not compiled
        i = 0
        while i < len(toks):
            while inline and i > inline[-1][1]:
                inline.pop()
            t = toks[i]
            if t[1] == "#" and i + 1 < len(toks) and toks[i + 1][1] in ("[", "!"):
                open_i = i + 1 if toks[i + 1][1] == "[" else i + 2
                close_i = match_close(toks, open_i)
                inner = toks[i + 1][1] == "!"
                body = toks[open_i + 1:close_i]
                if body and body[0][1] == "cfg" and len(body) > 2 and body[1][1] == "(":
                    value = eval_cfg(body[2:-1])
                    if inner and value is False:
                        for k in range(len(toks)):
                            excluded[k] = True
                        info["production"] = False
                        production = False
                        i = len(toks)
                        break
                    if not inner:
                        attrs.append(("cfg", value))
                elif body and body[0][1] == "path" and len(body) >= 3:
                    attrs.append(("path", body[2][1].strip('"')))
                i = close_i + 1
                continue
            start_attr_i = i
            if attrs:
                cfg_false = any(a == ("cfg", False) for a in attrs)
                path_attr = next((v for k, v in attrs if k == "path"), None)
                attrs = []
                end = item_end(toks, i)
                # find the attribute start: walk back over the attribute tokens
                a = start_attr_i - 1
                while a >= 0 and toks[a][1] == "]":
                    o = a
                    depth = 0
                    while o >= 0:
                        if toks[o][1] == "]":
                            depth += 1
                        elif toks[o][1] == "[":
                            depth -= 1
                            if depth == 0:
                                break
                        o -= 1
                    if o >= 1 and toks[o - 1][1] == "#":
                        a = o - 2
                    elif o >= 2 and toks[o - 1][1] == "!" and toks[o - 2][1] == "#":
                        a = o - 3
                    else:
                        break
                attr_start = a + 1
                decl = self.mod_decl(toks, i, end)
                if decl:
                    target = self.resolve(base, mod_dir, inline, decl, path_attr)
                    if target:
                        self.visit(target, production and not cfg_false and i > test_until)
                if cfg_false:
                    for k in range(attr_start, end + 1):
                        excluded[k] = True
                    test_until = max(test_until, end)
            decl = self.mod_decl(toks, i, item_end(toks, i)) if t[1] in ("mod", "pub") else None
            if decl and not attrs:
                target = self.resolve(base, mod_dir, inline, decl, None)
                if target:
                    self.visit(target, production and i > test_until)
                i = item_end(toks, i) + 1
                continue
            if t[1] == "mod" and i + 2 < len(toks) and toks[i + 2][1] == "{":
                inline.append((toks[i + 1][1], match_close(toks, i + 2)))
                i += 3
                continue
            i += 1
        for k, tok in enumerate(toks):
            target = "test" if excluded[k] else "prod"
            info[f"{target}_tokens"] += 1
            info[f"{target}_lines"].update(range(tok[2], tok[3] + 1))
        info["test_lines"] -= info["prod_lines"]

    @staticmethod
    def mod_decl(toks, i, end):
        """Module name when toks[i..=end] is `[pub[(..)]] mod name;`."""
        j = i
        if toks[j][1] == "pub":
            j += 1
            if j < len(toks) and toks[j][1] == "(":
                j = match_close(toks, j) + 1
        if j + 2 <= end and toks[j][1] == "mod" and toks[j + 2][1] == ";" and j + 2 == end:
            return toks[j + 1][1]
        return None

    def resolve(self, base, mod_dir, inline, name, path_attr):
        if path_attr:
            p = os.path.normpath(f"{base}/{path_attr}").replace("\\", "/")
            return p
        d = "/".join([mod_dir] + [n for n, _ in inline])
        for cand in (f"{d}/{name}.rs", f"{d}/{name}/mod.rs"):
            if self.src.exists(cand):
                return cand
        return None


def rust_counts(src):
    rc = RustCount(src)
    for root in ("src/lib.rs", "src/main.rs", "build.rs"):
        rc.visit(root, True)
    for f in sorted(src.files):
        if f.startswith("tests/") and f.endswith(".rs"):
            rc.visit(f, False)
    prod_sloc = sum(len(v["prod_lines"]) for v in rc.files.values())
    prod_tokens = sum(v["prod_tokens"] for v in rc.files.values())
    test_sloc = sum(len(v["test_lines"]) for v in rc.files.values())
    test_tokens = sum(v["test_tokens"] for v in rc.files.values())
    unreachable = sorted(f for f in src.files
                         if f.endswith(".rs") and (f.startswith("src/") or f.startswith("tests/"))
                         and f not in rc.files)
    by_area = {}
    for path, v in rc.files.items():
        parts = path.split("/")
        area = "/".join(parts[:2]) if len(parts) > 2 else path
        area = re.sub(r"\.rs$", "", area)
        a = by_area.setdefault(area, [0, 0])
        a[0] += len(v["prod_lines"])
        a[1] += v["prod_tokens"]
    return {
        "production_sloc": prod_sloc, "production_tokens": prod_tokens,
        "test_sloc": test_sloc, "test_tokens": test_tokens,
        "files": len(rc.files), "unreachable_files": unreachable,
        "by_area": dict(sorted(by_area.items(), key=lambda kv: -kv[1][1])),
    }


# ---------------------------------------------------------------- C-like (TS, JS, CSS) counting

def c_like_sloc(text, css=False):
    """Lines with at least one non-comment character, and a rough token count."""
    lines, tokens = set(), 0
    i, n, line = 0, len(text), 1
    while i < n:
        c = text[i]
        if c == "\n":
            line += 1
            i += 1
        elif c.isspace():
            i += 1
        elif text.startswith("/*", i):
            j = text.find("*/", i + 2)
            j = n if j < 0 else j + 2
            line += text.count("\n", i, j)
            i = j
        elif not css and text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j
        elif c in "'\"`":
            j = i + 1
            while j < n and text[j] != c:
                if c != "`" and text[j] == "\n":
                    break
                j += 2 if text[j] == "\\" else 1
            lines.update(range(line, line + text.count("\n", i, j) + 1))
            line += text.count("\n", i, j)
            tokens += 1
            i = j + 1
        else:
            m = re.match(r"[A-Za-z_$0-9]+", text[i:i + 200])
            i += m.end() if m else 1
            tokens += 1
            lines.add(line)
    return len(lines), tokens


def ui_counts(src):
    out = {"production_sloc": 0, "production_tokens": 0, "generated_sloc": 0,
           "test_sloc": 0, "embedded_js_css_sloc": 0}
    for f in sorted(src.files):
        ext = os.path.splitext(f)[1]
        if ext not in (".ts", ".mjs", ".js", ".css", ".html"):
            continue
        if f.startswith("ui/src/"):
            sloc, toks = c_like_sloc(src.read(f), css=ext == ".css")
            if ".gen." in f:
                out["generated_sloc"] += sloc
            else:
                out["production_sloc"] += sloc
                out["production_tokens"] += toks
        elif f.startswith("ui/test/"):
            out["test_sloc"] += c_like_sloc(src.read(f), css=ext == ".css")[0]
        elif f.startswith("src/"):
            out["embedded_js_css_sloc"] += c_like_sloc(src.read(f), css=ext == ".css")[0]
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rev")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--areas", type=int, default=0, help="print the N largest production areas")
    args = ap.parse_args()
    src = Source(args.rev)
    result = {"rev": git("rev-parse", args.rev).strip() if args.rev else "working-tree",
              "rust": rust_counts(src), "ui": ui_counts(src)}
    areas = result["rust"].pop("by_area")
    if args.json:
        print(json.dumps(result, indent=2))
    else:
        r, u = result["rust"], result["ui"]
        print(f"rev {result['rev']}")
        print(f"rust production: {r['production_sloc']} SLOC, {r['production_tokens']} tokens "
              f"({r['files']} files reached)")
        print(f"rust test:       {r['test_sloc']} SLOC, {r['test_tokens']} tokens")
        print(f"rust files not in the module graph: {len(r['unreachable_files'])}")
        for f in r["unreachable_files"]:
            print(f"  {f}")
        print(f"ui production:   {u['production_sloc']} SLOC, {u['production_tokens']} tokens "
              f"(generated {u['generated_sloc']} SLOC excluded)")
        print(f"ui test:         {u['test_sloc']} SLOC")
        print(f"embedded page JS/CSS in src: {u['embedded_js_css_sloc']} SLOC")
    if args.areas:
        for area, (sloc, toks) in list(areas.items())[:args.areas]:
            print(f"  {toks:>8} tokens {sloc:>7} SLOC  {area}")


if __name__ == "__main__":
    sys.exit(main())
