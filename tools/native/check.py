#!/usr/bin/env python3
"""Assertions on what a Veylo release package ships (tools/release.sh, tools/native/apk.sh).

Every check exits non-zero with one plain line saying what is wrong, so a bad build never reaches
users. Pure standard library, so it runs the same on the Linux, Windows and macOS runners.

  check.py tree <dir> <expected path>...        exactly these files (and no others) under <dir>
  check.py elf <file> [--needed A,B] [--max-glibc 2.39] [--no-debug] [--page-align 0x4000] [--contains TEXT]
  check.py pe <file> [--deny-import A,B] [--gui] [--contains TEXT]
  check.py run-version <executable> <version>   `<executable> --version` prints <version>, exits 0, no window
  check.py apk <apk> --abi ABI --version V --code N --badging FILE --xmltree FILE --licences NAME,...
               [--debuggable] [--class dev/veylo/x/Y]... [--contains TEXT]
  check.py privacy <folder>                     no keys, secrets, home paths or LAN addresses inside
  check.py signed-apk <apk>...                  each APK carries an APK Signature Scheme v2/v3 block
  check.py size <file>...                       each file is at most 256 MiB (the in-app updater's limit)
  check.py licences names                       the licence files every package carries (licenses/INDEX.txt)
  check.py licences copy <dest> [src=name]...   copy them (and extra src files under name) into <dest>
"""
import json
import os
import re
import struct
import subprocess
import sys
import zipfile

MAX_ASSET = 256 * 1024 * 1024


def fail(message):
    sys.exit(f"check: {message}")


def _read(path):
    with open(path, "rb") as f:
        return f.read()


def _text(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read()


# ---------------------------------------------------------------------------------------------
# File trees


def tree(root, expected):
    if not os.path.isdir(root):
        fail(f"{root} is not a folder")
    found = set()
    for dirpath, dirnames, files in os.walk(root):
        for name in files:
            found.add(os.path.relpath(os.path.join(dirpath, name), root).replace(os.sep, "/"))
        for name in dirnames:
            path = os.path.join(dirpath, name)
            if os.path.islink(path):
                found.add(os.path.relpath(path, root).replace(os.sep, "/"))
    want = set(expected)
    missing = sorted(want - found)
    extra = sorted(found - want)
    if missing or extra:
        fail(f"{root}: missing {missing or 'nothing'}, unexpected {extra or 'nothing'}")
    empty = sorted(p for p in want if os.path.getsize(os.path.join(root, p)) == 0 and not p.endswith(".veylo-bundle"))
    if empty:
        fail(f"{root}: empty files {empty}")
    print(f"tree ok: {root} holds exactly its {len(want)} expected files")


# ---------------------------------------------------------------------------------------------
# ELF (Linux binaries, Android libraries)


def elf_info(data):
    if data[:4] != b"\x7fELF":
        raise ValueError("not an ELF file")
    is64 = data[4] == 2
    end = "<" if data[5] == 1 else ">"
    if is64:
        (e_phoff, e_shoff) = struct.unpack_from(end + "QQ", data, 0x20)
        (e_phentsize, e_phnum, e_shentsize, e_shnum, e_shstrndx) = struct.unpack_from(end + "HHHHH", data, 0x36)
    else:
        (e_phoff, e_shoff) = struct.unpack_from(end + "II", data, 0x1C)
        (e_phentsize, e_phnum, e_shentsize, e_shnum, e_shstrndx) = struct.unpack_from(end + "HHHHH", data, 0x2A)
    loads = []
    dynamic = None
    for i in range(e_phnum):
        off = e_phoff + i * e_phentsize
        if is64:
            p_type, _flags, p_offset, _va, _pa, p_filesz, _memsz, p_align = struct.unpack_from(end + "IIQQQQQQ", data, off)
        else:
            p_type, p_offset, _va, _pa, p_filesz, _memsz, _flags, p_align = struct.unpack_from(end + "IIIIIIII", data, off)
        if p_type == 1:
            loads.append(p_align)
        elif p_type == 2:
            dynamic = (p_offset, p_filesz)
    sections = []
    for i in range(e_shnum):
        off = e_shoff + i * e_shentsize
        if is64:
            name, typ, _fl, addr, offset, size, link = struct.unpack_from(end + "IIQQQQI", data, off)
        else:
            name, typ, _fl, addr, offset, size, link = struct.unpack_from(end + "IIIIIII", data, off)
        sections.append({"name_off": name, "type": typ, "addr": addr, "offset": offset, "size": size, "link": link})
    if sections and e_shstrndx < len(sections):
        strtab = sections[e_shstrndx]
        for s in sections:
            start = strtab["offset"] + s["name_off"]
            s["name"] = data[start:data.index(b"\0", start)].decode("ascii", "replace")
    needed = []
    dynstr = next((s for s in sections if s.get("name") == ".dynstr"), None)
    if dynamic and dynstr:
        off, size = dynamic
        entry = 16 if is64 else 8
        for i in range(size // entry):
            tag, val = struct.unpack_from(end + ("qQ" if is64 else "iI"), data, off + i * entry)
            if tag == 0:
                break
            if tag == 1:  # DT_NEEDED
                start = dynstr["offset"] + val
                needed.append(data[start:data.index(b"\0", start)].decode())
    glibc = []
    if dynstr:
        chunk = data[dynstr["offset"]:dynstr["offset"] + dynstr["size"]]
        glibc = sorted({tuple(int(x) for x in m.group(1).split(b".")) for m in re.finditer(rb"(?<![\w.])GLIBC_(\d+(?:\.\d+)+)\0", chunk)})
    return {
        "bits": 64 if is64 else 32,
        "load_align": loads,
        "needed": needed,
        "debug": sorted(s["name"] for s in sections if s.get("name", "").startswith((".debug_", ".zdebug_"))),
        "glibc": glibc,
    }


def contains(data, text):
    return text.encode() in data or text.encode("utf-16-le") in data


def elf(path, needed=None, max_glibc=None, no_debug=False, page_align=None, must_contain=()):
    data = _read(path)
    try:
        info = elf_info(data)
    except (ValueError, struct.error, IndexError) as e:
        fail(f"{path}: unreadable ELF ({e})")
    name = os.path.basename(path)
    if needed is not None:
        extra = [n for n in info["needed"] if n not in needed]
        if extra:
            fail(f"{name} links libraries a release does not ship or the system may lack: {extra} (all: {info['needed']})")
    if max_glibc and info["glibc"]:
        top = info["glibc"][-1]
        limit = tuple(int(x) for x in max_glibc.split("."))
        if top > limit:
            fail(f"{name} needs glibc {'.'.join(map(str, top))}, newer than {max_glibc}: build it on the release runner (ubuntu-24.04)")
    if no_debug and info["debug"]:
        fail(f"{name} still carries debug sections {info['debug'][:4]}")
    if page_align:
        bad = [hex(a) for a in info["load_align"] if a < page_align]
        if bad or not info["load_align"]:
            fail(f"{name}: LOAD segments aligned {bad or 'none'}, need {hex(page_align)} (16 KB pages, Android 15+)")
    for text in must_contain:
        if not contains(data, text):
            fail(f"{name} does not contain {text!r}: is this the binary of this version?")
    print(f"elf ok: {name} ({info['bits']}-bit, needs {', '.join(info['needed']) or 'nothing'}"
          + (f", glibc ≤ {'.'.join(map(str, info['glibc'][-1]))}" if info["glibc"] else "") + ")")


# ---------------------------------------------------------------------------------------------
# PE (Windows)


def pe_info(data):
    if data[:2] != b"MZ":
        raise ValueError("not a PE file")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe:pe + 4] != b"PE\0\0":
        raise ValueError("no PE signature")
    coff = pe + 4
    machine, nsections = struct.unpack_from("<HH", data, coff)
    opt_size = struct.unpack_from("<H", data, coff + 16)[0]
    opt = coff + 20
    magic = struct.unpack_from("<H", data, opt)[0]
    subsystem = struct.unpack_from("<H", data, opt + 68)[0]
    dirs = opt + (112 if magic == 0x20B else 96)
    ndirs = struct.unpack_from("<I", data, dirs - 4)[0]
    sec = opt + opt_size
    sections = []
    for i in range(nsections):
        _name, vsize, vaddr, rawsize, rawptr = struct.unpack_from("<8sIIII", data, sec + i * 40)
        sections.append((vaddr, max(vsize, rawsize), rawptr))

    def rva(r):
        for vaddr, size, raw in sections:
            if vaddr <= r < vaddr + size:
                return raw + (r - vaddr)
        raise ValueError(f"RVA {r:#x} outside every section")

    def cstr(off):
        return data[off:data.index(b"\0", off)].decode("ascii", "replace")

    def directory(index):
        if index >= ndirs:
            return 0, 0
        return struct.unpack_from("<II", data, dirs + index * 8)

    imports, delayed = [], []
    r, size = directory(1)
    if r and size:
        off = rva(r)
        while True:
            desc = struct.unpack_from("<IIIII", data, off)
            if not any(desc):
                break
            imports.append(cstr(rva(desc[3])))
            off += 20
    r, size = directory(13)
    if r and size:
        off = rva(r)
        while True:
            desc = struct.unpack_from("<8I", data, off)
            if not any(desc):
                break
            delayed.append(cstr(rva(desc[1])))
            off += 32
    return {"machine": machine, "subsystem": subsystem, "imports": imports, "delayed": delayed}


def pe(path, deny=(), gui=False, must_contain=()):
    data = _read(path)
    try:
        info = pe_info(data)
    except (ValueError, struct.error, IndexError) as e:
        fail(f"{path}: unreadable PE ({e})")
    name = os.path.basename(path)
    if info["machine"] != 0x8664:
        fail(f"{name} is not an x64 binary (machine {info['machine']:#x})")
    bad = [d for d in info["imports"] if any(re.fullmatch(p, d, re.I) for p in deny)]
    if bad:
        fail(f"{name} imports {bad} at load time: it would not start where they are missing")
    if gui and info["subsystem"] != 2:
        print(f"::warning::{name} is a console program (subsystem {info['subsystem']}): a console window opens with it "
              "(add #![windows_subsystem = \"windows\"] to main.rs)")
    for text in must_contain:
        if not contains(data, text):
            fail(f"{name} does not contain {text!r}: is this the binary of this version?")
    print(f"pe ok: {name} imports {', '.join(info['imports'])}"
          + (f"; delay-loads {', '.join(info['delayed'])}" if info["delayed"] else ""))


# ---------------------------------------------------------------------------------------------
# `--version` of a built program


def run_version(exe, version):
    import shutil
    import tempfile
    env = dict(os.environ)
    # Never open a window: no display to open it on; and a throwaway store, never the user's.
    for k in ("DISPLAY", "WAYLAND_DISPLAY"):
        env.pop(k, None)
    data_dir = tempfile.mkdtemp(prefix="veylo-version-check-")
    env["VEYLO_DX_DATA"] = data_dir
    try:
        p = subprocess.run([exe, "--version"], capture_output=True, timeout=60, env=env, stdin=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        fail(f"{exe} --version did not exit within 60 s (it must print the version without opening a window)")
    except OSError as e:
        fail(f"{exe} --version could not run: {e}")
    finally:
        shutil.rmtree(data_dir, ignore_errors=True)
    out = (p.stdout + p.stderr).decode("utf-8", "replace").strip()
    if p.returncode != 0 or not re.search(rf"(?<![\w.]){re.escape(version)}(?![\w.])", out):
        fail(f"{os.path.basename(exe)} --version exited {p.returncode} and printed {out[:200]!r}, expected {version}")
    print(f"version ok: {os.path.basename(exe)} --version -> {out.splitlines()[0][:80]}")


def signed_apk(paths):
    """A release APK must carry an APK Signature Scheme v2/v3 block (never publish an unsigned one)."""
    for p in paths:
        data = _read(p)
        eocd = data.rfind(b"PK\x05\x06")
        if eocd < 0:
            fail(f"{os.path.basename(p)} is not a zip")
        cd_offset = struct.unpack_from("<I", data, eocd + 16)[0]
        if data[cd_offset - 16:cd_offset] != b"APK Sig Block 42":
            fail(f"{os.path.basename(p)} is not signed (no APK signing block)")
    print(f"signed ok: {len(paths)} APKs carry a v2/v3 signature block")


# ---------------------------------------------------------------------------------------------
# APK


def parse_xmltree(text):
    """`aapt2 dump xmltree --file AndroidManifest.xml` output -> nested dicts."""
    root = {"tag": "#root", "attrs": {}, "children": []}
    stack = [(-1, root)]
    attr_re = re.compile(r'^A: (?:[^=]*:)?([A-Za-z_][\w]*)(?:\(0x[0-9a-fA-F]+\))?=(.*)$')
    for raw in text.splitlines():
        if not raw.strip():
            continue
        indent = len(raw) - len(raw.lstrip(" "))
        line = raw.strip()
        if line.startswith("E: "):
            tag = re.sub(r" \(line=\d+\)$", "", line[3:]).rsplit(":", 1)[-1]
            while stack[-1][0] >= indent:
                stack.pop()
            node = {"tag": tag, "attrs": {}, "children": []}
            stack[-1][1]["children"].append(node)
            stack.append((indent, node))
        elif line.startswith("A: "):
            m = attr_re.match(line)
            if not m:
                continue
            while stack[-1][0] >= indent:
                stack.pop()
            value = re.match(r'^(.*?)(?: \(Raw: ".*"\))?$', m.group(2)).group(1)
            if len(value) >= 2 and value[0] == value[-1] == '"':
                value = value[1:-1]
            stack[-1][1]["attrs"][m.group(1)] = value
    return root


def walk(node):
    yield node
    for c in node["children"]:
        yield from walk(c)


def truthy(v):
    return v is not None and v.lower() in ("true", "0xffffffff", "-1")


def apk(path, abi, version, code, badging_file, xmltree_file, licences, debuggable=False, classes=(), must_contain=()):
    name = os.path.basename(path)
    badging = _text(badging_file)
    first = badging.splitlines()[0] if badging else ""
    want = f"package: name='dev.veylo.dx' versionCode='{code}' versionName='{version}'"
    if not first.startswith(want):
        fail(f"{name}: identity is {first!r}, expected {want!r} (installed copies would not take it as their update)")
    sdk = re.search(r"^(?:minSdkVersion|sdkVersion):'(\d+)'", badging, re.M)
    if not sdk or int(sdk.group(1)) > 26:
        fail(f"{name}: minSdk {sdk.group(1) if sdk else 'unknown'}, must be at most 26 (no installed device left behind)")
    # aapt2 nests uses-feature lines under an indented feature-group.
    lines = {line.strip() for line in badging.splitlines()}
    for feature in ("android.hardware.touchscreen", "android.software.leanback"):
        if f"uses-feature-not-required: name='{feature}'" not in lines:
            fail(f"{name}: {feature} is not marked required=false (Android TV, or the Play-style filter, would refuse it)")
    if ("application-debuggable" in lines) != debuggable:
        fail(f"{name}: badging says {'debuggable' if not debuggable else 'not debuggable'}")
    tree_ = parse_xmltree(_text(xmltree_file))
    nodes = list(walk(tree_))
    manifest = next((n for n in nodes if n["tag"] == "manifest"), None)
    if manifest is None:
        fail(f"{name}: couldn't read the manifest from aapt2's xmltree output")
    app = next((n for n in nodes if n["tag"] == "application"), None)
    if app is None:
        fail(f"{name}: the manifest has no <application>")
    problems = []
    perms = {n["attrs"].get("name") for n in nodes if n["tag"] == "uses-permission"}
    for p in ("android.permission.INTERNET", "android.permission.REQUEST_INSTALL_PACKAGES",
              "android.permission.ACCESS_NETWORK_STATE"):
        if p not in perms:
            problems.append(f"no {p}")
    if truthy(app["attrs"].get("debuggable")) != debuggable:
        problems.append("debuggable" if not debuggable else "not debuggable (test build)")
    if app["attrs"].get("allowBackup", "").lower() not in ("false", "0x0", "0"):
        problems.append("allowBackup is not false (the store holds keys)")
    if "dataExtractionRules" not in app["attrs"]:
        problems.append("no android:dataExtractionRules (Android 12+ copies the store to the next phone)")
    if "banner" not in app["attrs"]:
        problems.append("no android:banner (Android TV launcher row)")
    if app["attrs"].get("extractNativeLibs", "").lower() not in ("false", "0x0", "0"):
        problems.append("extractNativeLibs is not false")
    if not truthy(app["attrs"].get("usesCleartextTraffic")):
        problems.append("usesCleartextTraffic is not true (plain-http add-ons and LAN servers would break)")
    aliases = [n for n in nodes if n["tag"] == "activity-alias" and n["attrs"].get("name") == "dev.dioxus.main.MainActivity"]
    if not aliases:
        problems.append("no activity-alias dev.dioxus.main.MainActivity (home-screen and TV shortcuts would break)")
    else:
        alias = aliases[0]
        cats = {c["attrs"].get("name") for f in alias["children"] if f["tag"] == "intent-filter"
                for c in f["children"] if c["tag"] == "category"}
        acts = {c["attrs"].get("name") for f in alias["children"] if f["tag"] == "intent-filter"
                for c in f["children"] if c["tag"] == "action"}
        for c in ("android.intent.category.LAUNCHER", "android.intent.category.LEANBACK_LAUNCHER"):
            if c not in cats:
                problems.append(f"the launcher alias lacks {c}")
        if "android.intent.action.MAIN" not in acts:
            problems.append("the launcher alias lacks action MAIN")
        if not truthy(alias["attrs"].get("exported")):
            problems.append("the launcher alias is not exported")
        target = alias["attrs"].get("targetActivity")
        activity = next((n for n in nodes if n["tag"] == "activity" and n["attrs"].get("name") == target), None)
        if activity is None:
            problems.append(f"the launcher alias points at {target!r}, which is no activity of the app")
        elif activity["attrs"].get("launchMode") not in ("2", "singleTask"):
            # A second NativeActivity in the process is not supported by the Rust activity glue.
            problems.append(f"{target} is not launchMode singleTask")

        def lib_name(node):
            return next((m["attrs"].get("value") for m in node["children"] if m["tag"] == "meta-data"
                         and m["attrs"].get("name") == "android.app.lib_name"), None)
        # NativeActivity reads lib_name from the component that was launched: the alias itself.
        if lib_name(alias) != "veylo":
            problems.append("the launcher alias has no android.app.lib_name=veylo (the app would look for libmain.so)")
        if activity is not None and lib_name(activity) != "veylo":
            problems.append(f"{target} has no android.app.lib_name=veylo")
    schemes = {d["attrs"].get("scheme") for n in nodes if n["tag"] == "intent-filter"
               for d in n["children"] if d["tag"] == "data"}
    for s in ("stremio", "veylo"):
        if s not in schemes:
            problems.append(f"no {s}:// link filter")
    if problems:
        fail(f"{name}: " + "; ".join(problems))

    with zipfile.ZipFile(path) as z:
        return _apk_contents(z, path, name, abi, version, code, licences, classes, must_contain)


def _apk_contents(z, path, name, abi, version, code, licences, classes, must_contain):
    infos = {i.filename: i for i in z.infolist()}
    lib = f"lib/{abi}/libveylo.so"
    expected_fixed = {"AndroidManifest.xml", "resources.arsc", "classes.dex", lib}
    lic = {f"assets/licenses/{l}" for l in licences}
    missing = sorted((expected_fixed | lic) - set(infos))
    unexpected = sorted(n for n in infos if n not in expected_fixed and n not in lic and not n.startswith("res/")
                        and not re.fullmatch(r"META-INF/[^/]+\.(SF|RSA|EC|DSA)|META-INF/MANIFEST\.MF", n))
    if missing or unexpected:
        fail(f"{name}: missing {missing or 'nothing'}, unexpected {unexpected or 'nothing'}")
    if infos[lib].compress_type != zipfile.ZIP_STORED:
        fail(f"{name}: {lib} is compressed (extractNativeLibs=false needs it stored)")
    if infos["resources.arsc"].compress_type != zipfile.ZIP_STORED:
        fail(f"{name}: resources.arsc is compressed (Android 11+ refuses to install that)")
    # Stored and 16 KB aligned in the file, so Android maps it straight out of the APK.
    with open(path, "rb") as f:
        f.seek(infos[lib].header_offset)
        header = f.read(30)
        start = infos[lib].header_offset + 30 + struct.unpack_from("<H", header, 26)[0] + struct.unpack_from("<H", header, 28)[0]
    if start % 16384:
        fail(f"{name}: {lib} starts at offset {start}, not 16 KB aligned (zipalign -P 16)")
    dex = z.read("classes.dex")
    for cls in classes:
        if f"L{cls};".encode() not in dex:
            fail(f"{name}: classes.dex lacks {cls}")
    so = z.read(lib)
    android_libs = {"libc.so", "libm.so", "libdl.so", "liblog.so", "libandroid.so", "libEGL.so", "libGLESv1_CM.so",
                    "libGLESv2.so", "libGLESv3.so", "libjnigraphics.so", "libmediandk.so", "libOpenSLES.so",
                    "libaaudio.so", "libnativewindow.so", "libvulkan.so", "libz.so", "libsync.so", "libbinder_ndk.so",
                    "libamidi.so", "libcamera2ndk.so", "libneuralnetworks.so", "libOpenMAXAL.so"}
    info = elf_info(so)
    extra = [n for n in info["needed"] if n not in android_libs]
    if extra:
        fail(f"{name}: libveylo.so needs {extra}, which the APK does not ship")
    if info["debug"]:
        fail(f"{name}: libveylo.so still carries debug sections")
    if info["bits"] == 64 and any(a < 16384 for a in info["load_align"]):
        fail(f"{name}: libveylo.so LOAD segments are not 16 KB aligned")
    for text in must_contain:
        if not contains(so, text):
            fail(f"{name}: libveylo.so does not contain {text!r}: is this the library of this version?")
    others = sorted({n.split("/")[1] for n in infos if n.startswith("lib/")} - {abi})
    if others:
        fail(f"{name}: also holds other ABIs {others}")
    print(f"apk ok: {name} dev.veylo.dx {version} ({code}), {abi} only, {len(lic)} licence files, "
          f"libveylo.so {infos[lib].file_size / 1048576:.1f} MB needing {', '.join(info['needed'])}")


# ---------------------------------------------------------------------------------------------
# Privacy

BUILT = {"veylo", "veylo-dx.exe", "libveylo.so", "classes.dex", "resources.arsc", "AndroidManifest.xml",
         ".veylo-bundle", "Info.plist"}
TEXT_EXT = (".json", ".txt", ".md", ".plist", ".desktop", ".xml", ".html")
PRIVATE_KEY = re.compile(rb"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----\r?\n(?:[A-Za-z0-9+/=]{40,}\r?\n){2}")
# A LAN address with a port (adb wireless debugging, a local add-on or media server).
LAN = re.compile(rb"(?<![\d.])(?:192\.168|10\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01]))\.\d{1,3}\.\d{1,3}:\d{2,5}(?![\d])")
HOMES = [(b"/home/", b"/", {"runner"}), (b"/Users/", b"/", {"runner", "Shared"}),
         (b"C:\\Users\\", b"\\", {"runneradmin", "runner", "Public", "Default"})]


def home_paths(data):
    for prefix, sep, allowed in HOMES:
        for enc in ("utf-8", "utf-16-le"):
            p, s_ = prefix.decode().encode(enc), sep.decode().encode(enc)
            start = 0
            while (i := data.find(p, start)) >= 0:
                start = i + len(p)
                j = data.find(s_, start, start + 128 * len(s_))
                if j < 0:
                    continue
                try:
                    user = data[start:j].decode(enc)
                except UnicodeDecodeError:
                    continue
                if user and user not in allowed and re.fullmatch(r"[A-Za-z0-9._-]{1,64}", user):
                    return prefix.decode()
    return None


def privacy_needles(home):
    """Exact strings that must never be inside a release file."""
    needles = []
    data_home = os.environ.get("XDG_DATA_HOME") or os.path.join(os.path.expanduser("~"), ".local", "share")
    settings = os.path.join(data_home, "veylo-dx", "settings.json")
    sync_key = os.path.join(data_home, "veylo-dx", "sync-key.json")
    try:
        if os.path.isfile(settings):
            needles += [(v, "a key from local data") for k, v in json.loads(_text(settings)).items()
                        if k in ("tmdb_key", "rd_key") and isinstance(v, str) and len(v) >= 8]
        if os.path.isfile(sync_key):
            k = json.loads(_text(sync_key)).get("key")
            if isinstance(k, str) and len(k) >= 16:
                needles.append((k, "a key from local data"))
    except (OSError, ValueError):
        fail("couldn't read the local Veylo settings to look for keys")
    names = os.environ.get("VEYLO_PRIVACY_SECRETS",
                           "GH_TOKEN SENTRY_AUTH_TOKEN VEYLO_KEYSTORE_PASS ANDROID_KEYSTORE_PASSWORD").split()
    for n in names:
        v = os.environ.get(n, "")
        if len(v) >= 8:
            needles.append((v, f"the value of {n}"))
    for extra in os.environ.get("VEYLO_PRIVACY_NEEDLES", "").split("\n"):
        if len(extra.strip()) >= 6:
            needles.append((extra.strip(), "a private local string (your e-mail address or name)"))
    if home:
        needles.append((home, "your home folder path"))
    return needles


def privacy(folder):
    home = "" if os.environ.get("GITHUB_ACTIONS") == "true" else os.path.expanduser("~")
    if not home:
        print("Privacy check: CI runner, own home path not checked", file=sys.stderr)
    needles = privacy_needles(home)
    kinds = sorted({w for _, w in needles})
    print(f"Privacy check: {len(needles)} exact needles ({', '.join(kinds) or 'none'}), 4 patterns")
    if not needles and os.environ.get("VEYLO_PRIVACY_REQUIRE_NEEDLES") == "1":
        fail("Refusing to publish: the privacy check has no secret to look for (pass GH_TOKEN and the others to this step)")
    for dirpath, _, files in os.walk(folder):
        for name in files:
            path = os.path.join(dirpath, name)
            where = os.path.relpath(path, folder)
            data = _read(path)
            for text, what in needles:
                if text.encode() in data or text.encode("utf-16-le") in data:
                    fail(f"Refusing to publish: {what} is inside {where}")
            if PRIVATE_KEY.search(data):
                fail(f"Refusing to publish: a private key is inside {where}")
            if name in BUILT or name.endswith(TEXT_EXT):
                found = home_paths(data)
                if found:
                    fail(f"Refusing to publish: someone's home folder path ({found}<name>) is inside {where}")
            if name in BUILT:
                m = LAN.search(data)
                if m:
                    fail(f"Refusing to publish: a local network address ({m.group().decode()}) is inside {where}")
    print("Privacy check: no keys, secrets, local paths or LAN addresses in the release files.")


def size(paths):
    for p in paths:
        n = os.path.getsize(p)
        if n > MAX_ASSET:
            fail(f"{os.path.basename(p)} is {n / 1048576:.0f} MiB; installed copies refuse updates over 256 MiB")
    print(f"size ok: {len(paths)} files, each at most 256 MiB")


ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def licence_names():
    index = os.path.join(ROOT, "licenses", "INDEX.txt")
    names = []
    for line in _text(index).splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            names.append(line)
    if not names:
        fail("licenses/INDEX.txt lists nothing")
    return names


def licence_source(name):
    """licenses/<name>, or <repo root>/<name> for LICENSE, PRIVACY.md and THIRD_PARTY_LICENSES.md."""
    for path in (os.path.join(ROOT, "licenses", name), os.path.join(ROOT, name)):
        if os.path.isfile(path):
            if os.path.getsize(path) == 0:
                fail(f"licence file {name} is empty")
            return path
    fail(f"licence file {name} (licenses/INDEX.txt) is in neither licenses/ nor the repository root")


def licences(args):
    import shutil
    if args[:1] == ["names"]:
        names = licence_names()
        for n in names:
            licence_source(n)
        print(",".join(names))
    elif args[:1] == ["copy"] and len(args) >= 2:
        dest = args[1]
        os.makedirs(dest, exist_ok=True)
        for n in licence_names():
            shutil.copyfile(licence_source(n), os.path.join(dest, n))
        for pair in args[2:]:
            src, _, name = pair.partition("=")
            if not os.path.isfile(src) or os.path.getsize(src) == 0:
                fail(f"licence file {src} is missing or empty")
            shutil.copyfile(src, os.path.join(dest, name or os.path.basename(src)))
    else:
        fail("licences names | licences copy <dest> [src=name]...")


def main(argv):
    if not argv:
        fail(__doc__)
    cmd, args = argv[0], argv[1:]

    def opt(name, default=None, many=False):
        vals = []
        while name in args:
            i = args.index(name)
            vals.append(args[i + 1])
            del args[i:i + 2]
        return vals if many else (vals[-1] if vals else default)

    def flag(name):
        if name in args:
            args.remove(name)
            return True
        return False

    if cmd == "tree":
        tree(args[0], args[1:])
    elif cmd == "elf":
        needed = opt("--needed")
        max_glibc = opt("--max-glibc")
        align = opt("--page-align")
        texts = opt("--contains", many=True)
        no_debug = flag("--no-debug")
        elf(args[0], needed.split(",") if needed else None, max_glibc, no_debug, int(align, 0) if align else None, texts)
    elif cmd == "pe":
        deny = opt("--deny-import")
        texts = opt("--contains", many=True)
        gui = flag("--gui")
        pe(args[0], deny.split(",") if deny else (), gui, texts)
    elif cmd == "run-version":
        run_version(args[0], args[1])
    elif cmd == "apk":
        kw = dict(abi=opt("--abi"), version=opt("--version"), code=opt("--code"), badging_file=opt("--badging"),
                  xmltree_file=opt("--xmltree"), licences=[l for l in (opt("--licences") or "").split(",") if l],
                  classes=opt("--class", many=True), must_contain=opt("--contains", many=True),
                  debuggable=flag("--debuggable"))
        if None in (kw["abi"], kw["version"], kw["code"], kw["badging_file"], kw["xmltree_file"]):
            fail("apk needs --abi, --version, --code, --badging and --xmltree")
        apk(args[0], **kw)
    elif cmd == "privacy":
        privacy(args[0])
    elif cmd == "size":
        size(args)
    elif cmd == "signed-apk":
        signed_apk(args)
    elif cmd == "licences":
        licences(args)
    else:
        fail(f"unknown command {cmd}")


if __name__ == "__main__":
    main(sys.argv[1:])
