#!/usr/bin/env python3
"""Vendor crates.io dependencies from their GitHub repos.

crates.io itself (index.crates.io / static.crates.io) is unreachable in this
sandbox, but most crate source repos live on GitHub. This script:

1. fetches crates.io index entries via the GitHub contents API,
2. resolves the dependency graph from a set of root requirements,
   choosing the newest version whose `rust_version` is <= our rustc,
3. clones each selected crate from its repository (tag if available,
   otherwise the default branch when its version satisfies the requirement),
4. writes .cargo-checksum.json files so cargo accepts the directory source.

Usage: python3 scripts/vendor.py --roots-json roots.json [--out vendor]
"""
import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time

RUST_VERSION = (1, 94, 1)

NON_LINUX_OS = ["windows", "darwin", "wasm32", "wasi", "hermit", "fuchsia",
                "vxworks", "solaris", "haiku", "redox", "aix", "emscripten",
                "illumos", "freebsd", "netbsd", "openbsd", "dragonfly", "macos"]

# Repos for crates whose index entry has no (or a stale) repository field.
FALLBACK_REPOS = {
    "shakmaty": "https://github.com/niklasf/shakmaty",
    "anstream": "https://github.com/rust-cli/anstyle",
    "anstyle": "https://github.com/rust-cli/anstyle",
    "anstyle-parse": "https://github.com/rust-cli/anstyle",
    "anstyle-query": "https://github.com/rust-cli/anstyle",
    "colorchoice": "https://github.com/rust-cli/anstyle",
    "anyhow": "https://github.com/dtolnay/anyhow",
    "arrayvec": "https://github.com/bluss/arrayvec",
    "async-trait": "https://github.com/dtolnay/async-trait",
    "atomic-waker": "https://github.com/smol-rs/atomic-waker",
    "autocfg": "https://github.com/taiki-e/autocfg",
    "aws-lc-rs": "https://github.com/aws/aws-lc-rs",
    "base64": "https://github.com/marshallpierce/rust-base64",
    "bitflags": "https://github.com/bitflags/bitflags",
    "btoi": "https://github.com/niklasf/rust-btoi",
    "cfg-if": "https://github.com/rust-lang/cfg-if",
    "bytes": "https://github.com/tokio-rs/bytes",
    "clap": "https://github.com/clap-rs/clap",
    "clap_builder": "https://github.com/clap-rs/clap",
    "clap_derive": "https://github.com/clap-rs/clap",
    "clap_lex": "https://github.com/clap-rs/clap",
    "displaydoc": "https://github.com/yaahc/displaydoc",
    "errno": "https://github.com/lambda-fairy/rust-errno",
    "form_urlencoded": "https://github.com/servo/rust-url",
    "futures-channel": "https://github.com/rust-lang/futures-rs",
    "futures-core": "https://github.com/rust-lang/futures-rs",
    "futures-macro": "https://github.com/rust-lang/futures-rs",
    "futures-sink": "https://github.com/rust-lang/futures-rs",
    "futures-task": "https://github.com/rust-lang/futures-rs",
    "futures-util": "https://github.com/rust-lang/futures-rs",
    "heck": "https://github.com/withoutboats/heck",
    "http": "https://github.com/hyperium/http",
    "http-body": "https://github.com/hyperium/http-body",
    "http-body-util": "https://github.com/hyperium/http-body",
    "hyper-rustls": "https://github.com/rustls/hyper-rustls",
    "hyper-util": "https://github.com/hyperium/hyper-util",
    "icu_collections": "https://github.com/unicode-org/icu4x",
    "icu_locale_core": "https://github.com/unicode-org/icu4x",
    "icu_normalizer": "https://github.com/unicode-org/icu4x",
    "icu_normalizer_data": "https://github.com/unicode-org/icu4x",
    "icu_properties": "https://github.com/unicode-org/icu4x",
    "icu_properties_data": "https://github.com/unicode-org/icu4x",
    "icu_provider": "https://github.com/unicode-org/icu4x",
    "idna": "https://github.com/servo/rust-url",
    "idna_adapter": "https://github.com/hsivonen/idna_adapter",
    "is-terminal": "https://github.com/sunfishcode/is-terminal",
    "is_terminal_polyfill": "https://github.com/polyfill-rs/is_terminal_polyfill",
    "itoa": "https://github.com/dtolnay/itoa",
    "libc": "https://github.com/rust-lang/libc",
    "litemap": "https://github.com/unicode-org/icu4x",
    "log": "https://github.com/rust-lang/log",
    "memchr": "https://github.com/BurntSushi/memchr",
    "once_cell": "https://github.com/matklad/once_cell",
    "num-traits": "https://github.com/rust-num/num-traits",
    "openssl-probe": "https://github.com/rustls/openssl-probe",
    "percent-encoding": "https://github.com/servo/rust-url",
    "pin-project-lite": "https://github.com/taiki-e/pin-project-lite",
    "potential_utf": "https://github.com/unicode-org/icu4x",
    "ppv-lite86": "https://github.com/pexip/os-rust-ppv-lite86",
    "proc-macro2": "https://github.com/dtolnay/proc-macro2",
    "quote": "https://github.com/dtolnay/quote",
    "rand": "https://github.com/rust-random/rand",
    "rand_chacha": "https://github.com/rust-random/rand_chacha",
    "rand_core": "https://github.com/rust-random/rand_core",
    "reqwest": "https://github.com/seanmonstar/reqwest",
    "ring": "https://github.com/briansmith/ring",
    "rustls": "https://github.com/rustls/rustls",
    "rustls-native-certs": "https://github.com/rustls/rustls-native-certs",
    "rustls-pki-types": "https://github.com/rustls/pki-types",
    "rustls-webpki": "https://github.com/rustls/webpki",
    "ryu": "https://github.com/dtolnay/ryu",
    "serde": "https://github.com/serde-rs/serde",
    "serde_core": "https://github.com/serde-rs/serde",
    "serde_derive": "https://github.com/serde-rs/serde",
    "serde_json": "https://github.com/serde-rs/json",
    "serde_urlencoded": "https://github.com/nox/serde_urlencoded",
    "signal-hook-registry": "https://github.com/openkylin/rust-signal-hook-registry",
    "smallvec": "https://github.com/smallvec/smallvec",
    "socket2": "https://github.com/rust-lang/socket2",
    "stable_deref_trait": "https://github.com/Storyyeller/stable_deref_trait",
    "strsim": "https://github.com/rapidfuzz/strsim-rs",
    "syn": "https://github.com/dtolnay/syn",
    "sync_wrapper": "https://github.com/actyx/sync_wrapper",
    "thiserror": "https://github.com/dtolnay/thiserror",
    "thiserror-impl": "https://github.com/dtolnay/thiserror",
    "tinystr": "https://github.com/unicode-org/icu4x",
    "tokio": "https://github.com/tokio-rs/tokio",
    "tokio-macros": "https://github.com/tokio-rs/tokio",
    "tokio-rustls": "https://github.com/rustls/tokio-rustls",
    "tower-http": "https://github.com/tower-rs/tower-http",
    "tower-layer": "https://github.com/tower-rs/tower",
    "tower-service": "https://github.com/tower-rs/tower",
    "tracing-attributes": "https://github.com/tokio-rs/tracing",
    "tracing-core": "https://github.com/tokio-rs/tracing",
    "try-lock": "https://github.com/seanmonstar/try-lock",
    "unicode-ident": "https://github.com/dtolnay/unicode-ident",
    "untrusted": "https://github.com/briansmith/untrusted",
    "url": "https://github.com/servo/rust-url",
    "utf16_iter": "https://github.com/hsivonen/utf16_iter",
    "utf8_iter": "https://github.com/hsivonen/utf8_iter",
    "utf_types": "https://github.com/hsivonen/utf_types",
    "want": "https://github.com/seanmonstar/want",
    "webpki-roots": "https://github.com/rustls/webpki-roots",
    "write16": "https://github.com/hsivonen/write16",
    "writeable": "https://github.com/unicode-org/icu4x",
    "yoke": "https://github.com/unicode-org/icu4x",
    "yoke-derive": "https://github.com/unicode-org/icu4x",
    "zerocopy": "https://github.com/google/zerocopy",
    "zerocopy-derive": "https://github.com/google/zerocopy",
    "zerofrom": "https://github.com/unicode-org/icu4x",
    "zeroize": "https://github.com/RustCrypto/utils",
    "zerofrom-derive": "https://github.com/unicode-org/icu4x",
    "zerotrie": "https://github.com/unicode-org/icu4x",
    "zerovec": "https://github.com/unicode-org/icu4x",
    "zerovec-derive": "https://github.com/unicode-org/icu4x",
    "zmij": "https://github.com/dtolnay/zmij",
}


def log(msg):
    print(f"[vendor] {msg}", flush=True)


def run(cmd, cwd=None, check=True):
    return subprocess.run(cmd, cwd=cwd, check=check, capture_output=True, text=True)


# ---------------------------------------------------------------------------
# semver helpers
# ---------------------------------------------------------------------------

def parse_version(v):
    m = re.match(r"^(\d+)(?:\.(\d+))?(?:\.(\d+))?(.*)$", v)
    if not m:
        return None
    return (int(m.group(1)), int(m.group(2) or 0), int(m.group(3) or 0), m.group(4))


def cmp_version(a, b):
    aa, bb = parse_version(a), parse_version(b)
    if aa is None or bb is None:
        return 0
    if aa[:3] != bb[:3]:
        return -1 if aa[:3] < bb[:3] else 1
    if aa[3] == bb[3]:
        return 0
    if aa[3] == "":
        return 1
    if bb[3] == "":
        return -1
    return -1 if aa[3] < bb[3] else 1


def parse_req(req):
    req = req.strip()
    if req in ("*", ""):
        return [("*", None)]
    clauses = []
    for part in req.split(","):
        part = part.strip()
        m = re.match(r"^(===|==|=|>=|<=|>|<|\^|~)\s*(.+)$", part)
        if m:
            op, ver = m.group(1), m.group(2).strip()
        else:
            op, ver = "^", part
        clauses.append((op, ver))
    return clauses


def req_allows(clauses, ver):
    pv = parse_version(ver)
    if pv is None:
        return False
    for op, target in clauses:
        if op == "*":
            continue
        tv = parse_version(target)
        if tv is None:
            return False
        if op in ("=", "==", "==="):
            if cmp_version(ver, target) != 0:
                return False
        elif op == ">":
            if not (cmp_version(ver, target) > 0):
                return False
        elif op == ">=":
            if not (cmp_version(ver, target) >= 0):
                return False
        elif op == "<":
            if not (cmp_version(ver, target) < 0):
                return False
        elif op == "<=":
            if not (cmp_version(ver, target) <= 0):
                return False
        elif op == "^":
            if pv[:3] < tv[:3]:
                return False
            if tv[0] > 0:
                hi = (tv[0] + 1, 0, 0)
            elif tv[1] > 0:
                hi = (0, tv[1] + 1, 0)
            else:
                hi = (0, 0, tv[2] + 1)
            if not (tv[:3] <= pv[:3] < hi):
                return False
        elif op == "~":
            if pv[:3] < tv[:3]:
                return False
            hi = (tv[0], tv[1] + 1, 0)
            if not (tv[:3] <= pv[:3] < hi):
                return False
    return True


def rust_ok(entry):
    rv = entry.get("rust_version")
    if not rv:
        return True
    m = re.match(r"^(\d+)\.(\d+)", rv)
    if not m:
        return True
    return (int(m.group(1)), int(m.group(2)), 0) <= RUST_VERSION


# ---------------------------------------------------------------------------
# index
# ---------------------------------------------------------------------------

def index_path(name):
    n = name.lower()
    if len(n) == 1:
        return f"1/{n}"
    if len(n) == 2:
        return f"2/{n}"
    if len(n) == 3:
        return f"3/{n[0]}/{n}"
    return f"{n[0:2]}/{n[2:4]}/{n}"


class Index:
    """crates.io index entries fetched via the GitHub contents API."""

    def __init__(self):
        self.cache = {}

    def entry(self, name):
        if name in self.cache:
            return self.cache[name]
        path = index_path(name)
        url = f"https://api.github.com/repos/rust-lang/crates.io-index/contents/{path}?ref=master"
        entries = None
        for attempt in range(4):
            out = subprocess.run(
                ["curl", "-sS", "-m", "60", "-H", "Accept: application/vnd.github.raw+json", url],
                capture_output=True, text=True,
            )
            if out.returncode == 0 and out.stdout.strip():
                try:
                    entries = [json.loads(line) for line in out.stdout.splitlines() if line.strip()]
                    if entries and "vers" in entries[0]:
                        break
                except json.JSONDecodeError:
                    pass
            time.sleep(2 * (attempt + 1))
        if entries is None:
            raise RuntimeError(f"index fetch failed for {name}")
        self.cache[name] = entries
        return entries


# ---------------------------------------------------------------------------
# dependency resolution
# ---------------------------------------------------------------------------

def _eval_cfg(expr):
    """Evaluate a cfg expression for linux x86_64.

    Supports all(...), any(...), not(...) and leaf predicates like
    target_os = "linux", target_arch = "x86_64", unix, windows, etc.
    """
    expr = expr.strip()
    # all(...) / any(...) / not(...)
    m = re.match(r'^(all|any|not)\((.*)\)$', expr)
    if m:
        op = m.group(1)
        inner = _split_cfg_args(m.group(2))
        if op == "all":
            return all(_eval_cfg(a) for a in inner)
        if op == "any":
            return any(_eval_cfg(a) for a in inner)
        # not
        return not _eval_cfg(inner[0]) if len(inner) == 1 else False
    # leaf predicates
    # target_os = "..." / target_arch = "..." / target_family = "..."
    m = re.match(r'^(\w+)\s*=\s*"([^"]*)"$', expr)
    if m:
        key, val = m.group(1), m.group(2)
        if key == "target_os":
            return val == "linux"
        if key == "target_arch":
            return val == "x86_64"
        if key == "target_family":
            return val == "unix"
        # unknown key: conservative False
        return False
    # bare predicates: unix, windows, linux, etc.
    if expr == "unix":
        return True
    if expr in ("windows", "macos", "darwin", "ios", "freebsd", "wasm32"):
        return False
    if expr == "linux":
        return True
    # unknown predicate: conservative False (don't include unknown targets)
    return False


def _split_cfg_args(text):
    """Split cfg args on commas, respecting nested parentheses."""
    args = []
    depth = 0
    cur = ""
    in_str = False
    for ch in text:
        if ch == '"' :
            in_str = not in_str
        if not in_str:
            if ch == '(':
                depth += 1
            elif ch == ')':
                depth -= 1
            elif ch == ',' and depth == 0:
                args.append(cur)
                cur = ""
                continue
        cur += ch
    if cur.strip():
        args.append(cur)
    return [a.strip() for a in args if a.strip()]


def target_ok(target):
    """Decide whether a dependency applies to linux x86_64.

    Evaluates cfg expressions (all/any/not, target_os, target_arch, ...)
    for the linux x86_64 target.
    """
    if not target:
        return True
    # The target string may be a single cfg(...) or a comma-separated list
    # of cfg predicates (rare). Strip a leading cfg( wrapper if present.
    t = target.strip()
    if t.startswith("cfg(") and t.endswith(")"):
        t = t[4:-1].strip()
    return _eval_cfg(t)


def resolve(roots, index):
    """BFS dependency resolution allowing multiple versions per crate.

    A directory source can hold several versions of the same crate (cargo
    vendor does this too), so semver-incompatible requirements are satisfied
    by distinct versions rather than collapsing to one.

    roots: dict name -> {"req": str, "features": [str]}
    Returns dict (name, version) -> {"entry", "features", "reqs"}
    """
    # (name, version) -> info
    resolved = {}
    # name -> set of versions already picked
    versions_by_name = {}

    def pick(name, req):
        """Newest non-yanked, rust-ok version satisfying a single req."""
        for e in reversed(index.entry(name)):
            if e.get("yanked") or not rust_ok(e):
                continue
            if req_allows(parse_req(req), e["vers"]):
                return e
        return None

    def find_version(name, req):
        """Return an already-picked version of name satisfying req, or None."""
        for ver in versions_by_name.get(name, ()):
            if req_allows(parse_req(req), ver):
                return ver
        return None

    queue = []  # (name, version, entry, features, include_defaults)

    for name, spec in roots.items():
        e = pick(name, spec["req"])
        if e is None:
            raise RuntimeError(f"no version of root {name} matches {spec['req']}")
        ver = e["vers"]
        key = (name, ver)
        include_defaults = spec.get("default-features", True)
        resolved[key] = {"entry": e, "features": set(spec.get("features", [])), "reqs": [spec["req"]]}
        versions_by_name.setdefault(name, set()).add(ver)
        queue.append((name, ver, e, set(spec.get("features", [])), include_defaults))

    # processed feature-sets per (name, version) to avoid infinite re-queueing
    processed = set()

    while queue:
        name, ver, entry, features, include_defaults = queue.pop()
        feats_map = entry.get("features2", entry.get("features", {}))
        if include_defaults:
            enabled = set(entry.get("features", {}).get("default", []))
            enabled |= set(entry.get("features2", {}).get("default", []))
        else:
            enabled = set()
        enabled |= features

        sig = (name, ver, frozenset(enabled))
        if sig in processed:
            continue
        processed.add(sig)

        for dep in entry.get("deps", []):
            if dep.get("kind") == "dev":
                continue
            if not target_ok(dep.get("target")):
                continue
            req = dep["req"]
            real_name = dep.get("package", dep["name"])
            dep_name = dep["name"]
            if dep.get("optional"):
                # Expand the enabled feature set transitively: a feature may
                # reference other features, which in turn may enable dep:X.
                expanded = set(enabled)
                frontier = list(enabled)
                while frontier:
                    f = frontier.pop()
                    for item in feats_map.get(f, []) or []:
                        if item.startswith("dep:") or "/" in item:
                            continue
                        if item not in expanded:
                            expanded.add(item)
                            frontier.append(item)
                hit = False
                for f in expanded:
                    for item in feats_map.get(f, []) or []:
                        # `dep:X` enables dep X; `X/feature` also enables dep X
                        item_clean = item[4:] if item.startswith("dep:") else item.split("/")[0]
                        if item_clean == dep_name:
                            hit = True
                if not hit:
                    # Not enabled by any active feature. The vendored manifest
                    # will strip this optional dep (see flatten_manifest), so
                    # cargo won't require it to be present in the directory.
                    continue

            dep_features = set(dep.get("features", []))
            dep_defaults = dep.get("uses_default_features", True)

            # reuse an existing version of this crate if one satisfies req
            existing_ver = find_version(real_name, req)
            if existing_ver is not None:
                info = resolved[(real_name, existing_ver)]
                info["reqs"].append(req)
                before = set(info["features"])
                info["features"] |= dep_features
                if info["features"] != before:
                    queue.append((real_name, existing_ver, info["entry"], info["features"], dep_defaults))
                continue

            # need a new version
            e = pick(real_name, req)
            if e is None:
                continue
            new_ver = e["vers"]
            nf = set(dep_features)
            if dep_defaults:
                nf |= set(e.get("features", {}).get("default", []))
                nf |= set(e.get("features2", {}).get("default", []))
            key = (real_name, new_ver)
            if key not in resolved:
                resolved[key] = {"entry": e, "features": nf, "reqs": [req]}
                versions_by_name.setdefault(real_name, set()).add(new_ver)
            else:
                resolved[key]["reqs"].append(req)
                resolved[key]["features"] |= nf
            queue.append((real_name, new_ver, e, nf, dep_defaults))
    return resolved


# ---------------------------------------------------------------------------
# cloning
# ---------------------------------------------------------------------------

def gh_search_repos(name):
    url = ("https://api.github.com/search/repositories?q="
           + name.replace("-", " ") + "+language:rust&sort=stars&order=desc&per_page=8")
    out = subprocess.run(["curl", "-sS", "-m", "30", url], capture_output=True, text=True)
    try:
        data = json.loads(out.stdout)
    except json.JSONDecodeError:
        return []
    cands = []
    for item in data.get("items", []):
        rname = item.get("full_name", "")
        if name.lower().replace("-", "") in rname.lower().replace("-", "").replace("_", ""):
            cands.append("https://github.com/" + rname)
    return cands


def find_tag(crate, ver, repo):
    out = run(["git", "ls-remote", "--tags", repo], check=False)
    if out.returncode != 0:
        return None
    tags = [t.split("refs/tags/")[-1].rstrip("^{}") for t in out.stdout.splitlines()]
    exact = [t for t in tags if t in (f"v{ver}", ver, f"v/{ver}", f"/{ver}")]
    if exact:
        return exact[0]
    suffixed = [t for t in tags if t.endswith(f"-{ver}") or t.endswith(f"_{ver}")
                or t.endswith(f"@{ver}")]
    if suffixed:
        return sorted(suffixed, key=len)[0]
    return None


def find_package_dir(tmp, crate):
    """Find the subdirectory of a (possibly workspace) repo that is `crate`."""
    best = None
    for root, dirs, names in os.walk(tmp):
        dirs[:] = [d for d in dirs if d not in (".git", "target")]
        if "Cargo.toml" not in names:
            continue
        with open(os.path.join(root, "Cargo.toml"), encoding="utf-8", errors="replace") as f:
            text = f.read()
        if re.search(r'^\s*name\s*=\s*"%s"' % re.escape(crate), text, re.M):
            depth = root[len(tmp):].count(os.sep)
            if best is None or depth < best[0]:
                best = (depth, root)
    return best[1] if best else None


def read_version(crate_dir, root_text=None):
    with open(os.path.join(crate_dir, "Cargo.toml"), encoding="utf-8", errors="replace") as f:
        text = f.read()
    m = re.search(r'^version\s*=\s*"([^"]+)"', text, re.M)
    if m:
        return m.group(1)
    if root_text:
        root = load_toml(root_text)
        ws_pkg = (root.get("workspace", {}) or {}).get("package", {}) or {}
        if "version" in ws_pkg:
            return ws_pkg["version"]
    return None


def load_toml(text):
    import tomllib
    try:
        return tomllib.loads(text)
    except Exception:
        return {}


def inline_dep_spec(value):
    """Render a parsed dependency table as an inline-table spec string."""
    if isinstance(value, str):
        return 'version = "%s"' % value
    if not isinstance(value, dict):
        return ""
    parts = []
    if "version" in value:
        parts.append('version = "%s"' % value["version"])
    if value.get("default-features") is False:
        parts.append("default-features = false")
    if "features" in value:
        feats = ", ".join('"%s"' % f for f in value["features"])
        parts.append("features = [%s]" % feats)
    if value.get("optional"):
        parts.append("optional = true")
    if "package" in value:
        parts.append('package = "%s"' % value["package"])
    return ", ".join(parts)


def _clean_features(lines, dropped_dev_deps, normal_deps, stripped_optional,
                    present_in_output=None):
    """Clean the [features] section with fixpoint iteration.

    Removes references to dropped dev-dependencies and stripped optional
    deps, then removes features that became empty, then removes references
    to those removed features from other features. Repeats until stable.
    """
    # collect feature lines (between [features] and next section)
    feat_lines = []
    in_feat = False
    for line in lines:
        s = line.strip()
        if s.startswith("["):
            in_feat = (s == "[features]")
            continue
        if in_feat:
            feat_lines.append(line)

    # parse into dict: name -> list of items (preserving original quoting)
    # handles both single-line and multi-line arrays
    features = {}
    _i = 0
    while _i < len(feat_lines):
        raw = feat_lines[_i].strip()
        m = re.match(r"^([A-Za-z0-9_.-]+)\s*=\s*\[", raw)
        if not m:
            _i += 1
            continue
        name = m.group(1)
        # accumulate text until we find the closing ]
        # check if the opening line already has the closing ] (single-line)
        body_parts = ["[" + raw[m.end():]]
        _j = _i
        if "]" in raw[m.end():]:
            # single-line feature: body is complete
            pass
        else:
            # multi-line: accumulate subsequent lines
            _j = _i + 1
            while _j < len(feat_lines) and "]" not in feat_lines[_j]:
                body_parts.append(feat_lines[_j])
                _j += 1
            if _j < len(feat_lines):
                body_parts.append(feat_lines[_j])
        body = "".join(body_parts)
        # extract content between [ and ]
        lb = body.find("[")
        rb = body.rfind("]")
        if lb >= 0 and rb > lb:
            inner = body[lb + 1:rb]
            items = [i.strip().strip('"') for i in inner.split(",") if i.strip()]
        else:
            items = []
        features[name] = items
        _i = _j + 1

    if not features:
        return []

    bad = set(dropped_dev_deps) | set(stripped_optional)

    # valid names for feature references: feature names + dep names that
    # actually appear in the output (normal deps + non-skipped target deps,
    # minus stripped optional deps)
    if present_in_output is None:
        valid_deps = normal_deps - set(stripped_optional)
    else:
        valid_deps = present_in_output - set(stripped_optional)

    # fixpoint: remove bad refs, then empty features, then refs to removed
    # NOTE: only remove features that BECAME empty due to bad-ref removal;
    # features that were originally empty (e.g. `default = []`, `rt = []`)
    # are valid and must be kept.
    originally_empty = {name for name, items in features.items() if not items}
    removed = set()
    while True:
        changed = False
        # 1. remove items referencing bad deps, removed features, or
        #    non-existent features/deps (e.g. `nightly` in hashbrown)
        for name in list(features):
            kept = []
            for item in features[name]:
                base = item[4:] if item.startswith("dep:") else item
                base = base.split("?")[0].split("/")[0]
                if (base in bad or base in removed
                        or base not in features and base not in valid_deps):
                    changed = True
                    continue
                kept.append(item)
            if len(kept) != len(features[name]):
                features[name] = kept
                changed = True
        # 2. remove features that became empty (but not originally-empty ones)
        for name in list(features):
            if not features[name] and name not in originally_empty:
                del features[name]
                removed.add(name)
                changed = True
        if not changed:
            break

    # output cleaned feature lines
    out = []
    for name, items in features.items():
        if items:
            quoted = ", ".join('"%s"' % i for i in items)
            out.append(f"{name} = [{quoted}]")
        else:
            out.append(f"{name} = []")
    return out


def flatten_manifest(crate_dir, version, root_text, resolved_names=None):
    """Make a vendored Cargo.toml self-contained.

    Resolves `workspace = true` inheritances against the repository's root
    manifest, drops dev-dependencies (and feature references to them), strips
    optional dependencies that are not in the resolved graph, and rewrites
    path dependencies to version dependencies (looking up vendored siblings
    when possible).

    resolved_names: set of crate names present in the vendor directory.
    Optional deps not in this set are stripped so cargo's directory source
    does not require them.
    """
    root = load_toml(root_text)
    ws_pkg = (root.get("workspace", {}) or {}).get("package", {}) or {}
    ws_deps = (root.get("workspace", {}) or {}).get("dependencies", {}) or {}

    with open(os.path.join(crate_dir, "Cargo.toml"), encoding="utf-8", errors="replace") as f:
        lines = f.read().splitlines()

    def strip_comment(text):
        return text.split(" # ", 1)[0].strip() if " # " in text else text.strip()

    # collect names of dev-dependencies that will be dropped, and the set of
    # normal dependencies (a name can be both)
    dropped_dev_deps = set()
    normal_deps = set()
    optional_deps = set()
    _sec = ""
    for line in lines:
        _st = line.strip()
        if _st.startswith("["):
            _sec = _st
        _is_dev = "dev-dependencies" in _sec
        _is_deps = _sec == "[dependencies]" or (
            _sec.startswith("[target.") and ".dependencies" in _sec
        )
        if _is_dev:
            _m = re.match(r"^([A-Za-z0-9_.-]+)\s*=", _st)
            if _m:
                dropped_dev_deps.add(_m.group(1).split(".")[0])
        if _is_deps and not _is_dev:
            # only match real dep declarations at column 0; sub-keys like
            # `optional = true` inside a `{ ... }` table are indented
            if line[:1] in (" ", "\t"):
                continue
            _m = re.match(r"^([A-Za-z0-9_.-]+)\s*=", _st)
            if _m:
                dep_name = _m.group(1).split(".")[0]
                normal_deps.add(dep_name)
                # check if this dep is optional
                rest = _st[_m.end():]
                if re.search(r"optional\s*=\s*true", rest):
                    optional_deps.add(dep_name)

    # collect deps from target sections that will be SKIPPED (cfg false on
    # linux). These deps won't appear in the output, so feature references
    # to them must also be stripped — even if the dep name is in
    # resolved_names (it may be vendored as a separate root crate but not
    # actually declared in this manifest's output).
    # A dep is only "skipped" if it appears ONLY in skipped target sections
    # and NOT in [dependencies] or any non-skipped target section.
    skipped_sections = set()
    _sec = ""
    for line in lines:
        _st = line.strip()
        if _st.startswith("["):
            _sec = _st
            if _sec.startswith("[target."):
                _tm = re.match(r"^\[target\.(.+?)\.dependencies(\.[\w-]+)?\]$", _sec)
                if _tm:
                    _cfg = _tm.group(1).strip().strip("'\"")
                    if _cfg.startswith("cfg(") and _cfg.endswith(")"):
                        _cfg = _cfg[4:-1].strip()
                    if not _eval_cfg(_cfg):
                        skipped_sections.add(_sec)
    # collect dep names from all non-skipped dependency sections
    present_in_output = set(normal_deps)  # [dependencies] deps are always kept
    _sec = ""
    for line in lines:
        _st = line.strip()
        if _st.startswith("["):
            _sec = _st
        if _sec.startswith("[target.") and ".dependencies" in _sec and _sec not in skipped_sections:
            if line[:1] in (" ", "\t"):
                continue
            _m = re.match(r"^([A-Za-z0-9_.-]+)\s*=", _st)
            if _m:
                present_in_output.add(_m.group(1).split(".")[0])
    # now collect deps that appear ONLY in skipped sections
    skipped_target_deps = set()
    _sec = ""
    for line in lines:
        _st = line.strip()
        if _st.startswith("["):
            _sec = _st
        if _sec in skipped_sections:
            if line[:1] in (" ", "\t"):
                continue
            _m = re.match(r"^([A-Za-z0-9_.-]+)\s*=", _st)
            if _m:
                dn = _m.group(1).split(".")[0]
                if dn not in present_in_output:
                    skipped_target_deps.add(dn)

    # optional deps not in the resolved graph get stripped entirely
    stripped_optional = set()
    if resolved_names is not None:
        for dep in optional_deps:
            if dep not in resolved_names:
                stripped_optional.add(dep)
    # also strip deps that are only in skipped target sections (they won't
    # be in the output, so feature refs to them are invalid)
    stripped_optional |= skipped_target_deps
    # also drop feature references to stripped optional deps
    if stripped_optional:
        dropped_dev_deps |= stripped_optional

    # pre-compute cleaned feature lines with fixpoint iteration
    cleaned_features = _clean_features(lines, dropped_dev_deps, normal_deps,
                                       stripped_optional, present_in_output)

    out = []
    section = ""
    feature_idx = 0
    in_features = False
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("["):
            section = stripped
            if "dev-dependencies" in section or section.strip() == "[lints]":
                continue
            # skip target-specific dependency sections that don't apply to linux
            if section.startswith("[target."):
                # extract the cfg expression from [target.'cfg(...)'.dependencies]
                # or [target.'cfg(...)'.dependencies.{name}]
                m = re.match(r"^\[target\.(.+?)\.dependencies(\.[\w-]+)?\]$", section)
                if m:
                    cfg_expr = m.group(1).strip().strip("'\"")
                    # _eval_cfg expects the inner expression; strip cfg(...) wrapper
                    if cfg_expr.startswith("cfg(") and cfg_expr.endswith(")"):
                        cfg_expr = cfg_expr[4:-1].strip()
                    if not _eval_cfg(cfg_expr):
                        section = "__skipped_target__"
                        continue
            in_features = (section == "[features]")
            feature_idx = 0
            out.append(line)
            continue
        if "dev-dependencies" in section or section.strip() == "[lints]" or section == "__skipped_target__":
            continue

        # skip optional deps that are not in the resolved graph
        if section.startswith("[dependencies]") or (
            section.startswith("[target.") and ".dependencies" in section
        ):
            _dm = re.match(r"^([A-Za-z0-9_.-]+)\s*=", stripped)
            if _dm and _dm.group(1).split(".")[0] in stripped_optional:
                continue

        match_line = strip_comment(stripped)

        # sanitize feature lines that reference dropped dev-dependencies or
        # stripped optional deps (use pre-computed cleaned features)
        if in_features:
            if feature_idx < len(cleaned_features):
                out.append(cleaned_features[feature_idx])
                feature_idx += 1
                continue
            else:
                # line was removed by cleaning; skip
                continue

        # dotted inheritance: `key.workspace = true` (dep or package key)
        m = re.match(r"^([A-Za-z0-9_.-]+)\.workspace = true\s*$", match_line)
        if m:
            key = m.group(1).split(".")[0]
            if key in ws_deps:
                spec = inline_dep_spec(ws_deps[key])
                if spec:
                    out.append(f"{m.group(1)} = {{ {spec} }}")
            elif key == "version":
                out.append(f"version = \"{version}\"")
            elif key in ws_pkg:
                val = ws_pkg[key]
                if isinstance(val, str):
                    out.append(f"{key} = \"{val}\"")
                elif isinstance(val, bool):
                    out.append(f"{key} = {str(val).lower()}")
            continue

        # inline inheritance: `name = { workspace = true, ... }`
        m = re.match(r"^([A-Za-z0-9_.-]+) = \{ workspace = true(,.*)?\s*\}($| #.*)", match_line)
        if m:
            name = m.group(1).split(".")[0]
            extra = m.group(2) or ""
            if name in ws_deps:
                spec = inline_dep_spec(ws_deps[name])
                if spec:
                    out.append(f"{m.group(1)} = {{ {spec}{extra} }}")
            continue

        # path dependency -> version dependency
        m = re.match(r"^([A-Za-z0-9_.-]+) = \{ (.+)\s*\}($| #.*)", match_line)
        if m and re.search(r"\bpath\s*=", m.group(2)):
            name = m.group(1).split(".")[0]
            opt = "optional = true" in m.group(2)
            feats = re.search(r"features = \[([^\]]*)\]", m.group(2))
            feat_txt = ""
            if feats:
                inner = [f.strip().strip('"') for f in feats.group(1).split(",") if f.strip()]
                feat_txt = ", features = [%s]" % ", ".join('"%s"' % f for f in inner)
            df = ", default-features = false" if "default-features = false" in m.group(2) else ""
            parent = os.path.dirname(crate_dir)
            sibling_dir = os.path.join(parent, name)
            if not os.path.isfile(os.path.join(sibling_dir, "Cargo.toml")):
                # multi-version crates live in name-version dirs; find one
                for entry in os.listdir(parent):
                    if entry == name or entry.startswith(name + "-"):
                        cand = os.path.join(parent, entry)
                        if os.path.isfile(os.path.join(cand, "Cargo.toml")):
                            sibling_dir = cand
                            break
            if os.path.isfile(os.path.join(sibling_dir, "Cargo.toml")):
                sib_ver = read_version(sibling_dir)
                opt_txt = ", optional = true" if opt else ""
                out.append(f"{m.group(1)} = {{ version = \"{sib_ver}\"{df}{opt_txt}{feat_txt} }}")
            else:
                opt_txt = ", optional = true" if opt else ""
                out.append(f"{m.group(1)} = {{ version = \"*\"{opt_txt} }}")
            continue

        out.append(line)

    with open(os.path.join(crate_dir, "Cargo.toml"), "w", encoding="utf-8") as f:
        f.write("\n".join(out) + "\n")


def stage_package(repo, crate, tag, work):
    """Clone repo into `work` and stage the `crate` package directory inside it.

    Returns (staged_dir, root_manifest_text) or (None, None).
    """
    shutil.rmtree(work, ignore_errors=True)
    is_sha = bool(tag) and re.fullmatch(r"[0-9a-f]{7,40}", tag)
    # Arbitrary SHAs can't be fetched with --depth 1 from GitHub; use full clone.
    depth_args = [] if is_sha else ["--depth", "1"]
    args = ["git", "clone"] + depth_args + ["--quiet", repo, work]
    if tag and not is_sha:
        args += ["--branch", tag]
    out = run(args, check=False)
    if out.returncode != 0 and not os.path.isdir(work):
        return None, None
    if is_sha:
        out = run(["git", "-C", work, "checkout", "--quiet", tag], check=False)
        if out.returncode != 0:
            shutil.rmtree(work, ignore_errors=True)
            return None, None
    root_text = ""
    root_path = os.path.join(work, "Cargo.toml")
    if os.path.isfile(root_path):
        with open(root_path, encoding="utf-8", errors="replace") as f:
            root_text = f.read()
    pkg_dir = find_package_dir(work, crate)
    if pkg_dir is None:
        return None, None
    if pkg_dir == work:
        return work, root_text
    staged = os.path.join(work, "_staged")
    shutil.rmtree(staged, ignore_errors=True)
    shutil.copytree(pkg_dir, staged)
    return staged, root_text


# Known commits for crates that have no version tag on their repo.
# Maps crate name -> commit SHA to try if find_tag fails and default branch
# version doesn't satisfy the requirement.
KNOWN_COMMITS = {
    "untrusted": "c3a0e38",
    "ring": "2723abbca9e83347d82b056d5b239c6604f786df",
    "socket2": "97fb0ab8001d34318eeb3ed3830bc656b06eb8df",
}


def clone_crate(crate, ver, req, repo, dest, resolved_names=None):
    """Clone `crate` at `ver` from `repo` into `dest`.

    Prefers the version tag; falls back to the default branch when its
    Cargo.toml version satisfies the requirement (shared workspace tags may
    point at another crate's release).  If no tag and default branch doesn't
    match, tries a known commit from KNOWN_COMMITS.
    """
    if os.path.exists(dest):
        shutil.rmtree(dest)
    work = dest + ".work"
    tag = find_tag(crate, ver, repo)

    # If a known commit exists for this crate, prefer it over the default
    # branch (the default branch may be newer and have incompatible deps).
    commit = KNOWN_COMMITS.get(crate)
    if commit and not tag:
        log(f"  {crate}: no tag, trying known commit {commit}")
        staged, root_text = stage_package(repo, crate, commit, work)
        actual = read_version(staged, root_text) if staged else None
        if staged and actual != ver and not req_allows(parse_req(req), actual or ""):
            # commit version doesn't satisfy; fall back to default branch
            staged, root_text = stage_package(repo, crate, None, work)
            actual = read_version(staged, root_text) if staged else None
    else:
        staged, root_text = stage_package(repo, crate, tag, work)
        actual = read_version(staged, root_text) if staged else None
        if actual != ver and not req_allows(parse_req(req), actual or ""):
            if tag:
                log(f"  {crate}: tag {tag} has version {actual}, retrying default branch")
                staged, root_text = stage_package(repo, crate, None, work)
                actual = read_version(staged, root_text) if staged else None
            # try a known commit
            if actual != ver and not req_allows(parse_req(req), actual or ""):
                commit = KNOWN_COMMITS.get(crate)
                if commit:
                    log(f"  {crate}: trying commit {commit}")
                    staged, root_text = stage_package(repo, crate, commit, work)
                    actual = read_version(staged, root_text) if staged else None
    if staged is None:
        log(f"  {crate}: package not found in {repo}")
        return False
    if actual != ver and not req_allows(parse_req(req), actual or ""):
        log(f"  {crate}: version {actual} does not satisfy {req} (wanted {ver})")
        shutil.rmtree(work, ignore_errors=True)
        return False
    if actual != ver:
        log(f"  {crate}: using version {actual} (wanted {ver})")

    flatten_manifest(staged, actual or ver, root_text, resolved_names)

    os.makedirs(os.path.dirname(dest) or ".", exist_ok=True)
    if os.path.exists(dest):
        shutil.rmtree(dest)
    shutil.move(staged, dest)
    shutil.rmtree(work, ignore_errors=True)
    return True


def write_checksums(crate_dir):
    files = {}
    for root, dirs, names in os.walk(crate_dir):
        dirs[:] = [d for d in dirs if d != ".git"]
        for n in names:
            p = os.path.join(root, n)
            rel = os.path.relpath(p, crate_dir)
            if rel == ".cargo-checksum.json":
                continue
            with open(p, "rb") as f:
                files[rel] = hashlib.sha256(f.read()).hexdigest()
    with open(os.path.join(crate_dir, ".cargo-checksum.json"), "w", encoding="utf-8") as f:
        json.dump({"files": files, "package": None}, f)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--roots-json", required=True)
    ap.add_argument("--out", default="vendor")
    args = ap.parse_args()

    with open(args.roots_json, encoding="utf-8") as f:
        roots = json.load(f)

    index = Index()
    resolved = resolve(roots, index)
    log(f"resolved {len(resolved)} crate-versions")

    # group by name to decide directory naming
    by_name = {}
    for (name, ver), info in resolved.items():
        by_name.setdefault(name, []).append((ver, info))

    resolved_names = set(by_name.keys())

    missing_repo = []
    ok = 0
    for name in sorted(by_name):
        versions = sorted(by_name[name], key=lambda t: t[0])
        multi = len(versions) > 1
        for ver, info in versions:
            e = info["entry"]
            repos = []
            if e.get("repository"):
                repos.append(e["repository"].rstrip("/"))
            if name in FALLBACK_REPOS:
                repos.append(FALLBACK_REPOS[name].rstrip("/"))
            repos = [r.replace("git://", "https://") for r in repos]
            if not repos:
                time.sleep(6.5)
                repos = gh_search_repos(name)
                log(f"searched github for {name}: {repos}")
            req = info["reqs"][0] if info["reqs"] else "*"
            # single-version crates keep their bare name; multi-version get
            # a name-version directory (cargo directory sources support this)
            dest_name = f"{name}-{ver}" if multi else name
            dest = os.path.join(args.out, dest_name)
            if os.path.isdir(dest):
                ok += 1
                continue
            cloned = False
            for repo in repos:
                log(f"vendor {name} {ver} from {repo}")
                if clone_crate(name, ver, req, repo, dest, resolved_names):
                    write_checksums(dest)
                    cloned = True
                    ok += 1
                    break
            if not cloned:
                missing_repo.append((name, ver, repos))

    log(f"vendored {ok}/{len(resolved)}")
    if missing_repo:
        log("MISSING (manual handling needed):")
        for m in missing_repo:
            log(f"  {m}")
        sys.exit(2)


if __name__ == "__main__":
    main()
