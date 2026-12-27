#!/usr/bin/env python3
"""Offline tests for tools/native/check.py:  python3 -m unittest discover -s tools/native -p 'test_*.py'"""
import os
from pathlib import Path
import struct
import tempfile
import unittest
from unittest import mock
import zipfile

import check

# The shape `aapt2 dump xmltree --file AndroidManifest.xml` prints (tools/aapt2/Debug.cpp XmlPrinter):
# children two levels deeper than their element, attributes one level deeper.
XMLTREE = '''N: android=http://schemas.android.com/apk/res/android (line=2)
  E: manifest (line=2)
    A: http://schemas.android.com/apk/res/android:versionCode(0x0101021b)=1500
    A: http://schemas.android.com/apk/res/android:versionName(0x0101021c)="0.15.0" (Raw: "0.15.0")
    A: package="dev.veylo.dx" (Raw: "dev.veylo.dx")
      E: uses-sdk (line=4)
        A: http://schemas.android.com/apk/res/android:minSdkVersion(0x0101020c)=26
      E: uses-permission (line=5)
        A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.permission.INTERNET" (Raw: "android.permission.INTERNET")
      E: uses-permission (line=6)
        A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.permission.REQUEST_INSTALL_PACKAGES" (Raw: "android.permission.REQUEST_INSTALL_PACKAGES")
      E: uses-permission (line=7)
        A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.permission.ACCESS_NETWORK_STATE" (Raw: "android.permission.ACCESS_NETWORK_STATE")
      E: application (line=8)
        A: http://schemas.android.com/apk/res/android:label(0x01010001)="Veylo" (Raw: "Veylo")
        A: http://schemas.android.com/apk/res/android:icon(0x01010002)=@0x7f0d0000
        A: http://schemas.android.com/apk/res/android:banner(0x10103f2)=@0x7f070000
        A: http://schemas.android.com/apk/res/android:allowBackup(0x01010280)=false
        A: http://schemas.android.com/apk/res/android:dataExtractionRules(0x01010634)=@0x7f100000
        A: http://schemas.android.com/apk/res/android:extractNativeLibs(0x010104ea)=false
        A: http://schemas.android.com/apk/res/android:usesCleartextTraffic(0x010104ec)=true
          E: activity (line=10)
            A: http://schemas.android.com/apk/res/android:name(0x01010003)="dev.veylo.nativeapp.VeyloActivity" (Raw: "dev.veylo.nativeapp.VeyloActivity")
            A: http://schemas.android.com/apk/res/android:exported(0x01010010)=true
            A: http://schemas.android.com/apk/res/android:launchMode(0x0101001d)=2
              E: meta-data (line=12)
                A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.app.lib_name" (Raw: "android.app.lib_name")
                A: http://schemas.android.com/apk/res/android:value(0x01010024)="veylo" (Raw: "veylo")
              E: intent-filter (line=13)
                  E: action (line=14)
                    A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.intent.action.VIEW" (Raw: "android.intent.action.VIEW")
                  E: data (line=17)
                    A: http://schemas.android.com/apk/res/android:scheme(0x01010027)="stremio" (Raw: "stremio")
                  E: data (line=18)
                    A: http://schemas.android.com/apk/res/android:scheme(0x01010027)="veylo" (Raw: "veylo")
          E: activity-alias (line=21)
            A: http://schemas.android.com/apk/res/android:name(0x01010003)="dev.dioxus.main.MainActivity" (Raw: "dev.dioxus.main.MainActivity")
            A: http://schemas.android.com/apk/res/android:exported(0x01010010)=true
            A: http://schemas.android.com/apk/res/android:targetActivity(0x01010202)="dev.veylo.nativeapp.VeyloActivity" (Raw: "dev.veylo.nativeapp.VeyloActivity")
              E: meta-data (line=23)
                A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.app.lib_name" (Raw: "android.app.lib_name")
                A: http://schemas.android.com/apk/res/android:value(0x01010024)="veylo" (Raw: "veylo")
              E: intent-filter (line=24)
                  E: action (line=25)
                    A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.intent.action.MAIN" (Raw: "android.intent.action.MAIN")
                  E: category (line=26)
                    A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.intent.category.LAUNCHER" (Raw: "android.intent.category.LAUNCHER")
                  E: category (line=27)
                    A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.intent.category.LEANBACK_LAUNCHER" (Raw: "android.intent.category.LEANBACK_LAUNCHER")
'''
BADGING = ("package: name='dev.veylo.dx' versionCode='1500' versionName='0.15.0' platformBuildVersionName='16' "
           "platformBuildVersionCode='36'\nminSdkVersion:'26'\ntargetSdkVersion:'35'\n"
           "feature-group: label=''\n  uses-gl-es: '0x30000'\n"
           "  uses-feature-not-required: name='android.hardware.touchscreen'\n"
           "  uses-feature-not-required: name='android.software.leanback'\n")


def tiny_elf64(needed=("libc.so",), align=0x4000):
    """A minimal little-endian ELF64 .so: one LOAD, one DYNAMIC, .dynstr and .shstrtab."""
    dynstr = b"\0" + b"\0".join(n.encode() for n in needed) + b"\0"
    shstr = b"\0.dynstr\0.shstrtab\0"
    offs, o = [], 1
    for n in needed:
        offs.append(o)
        o += len(n) + 1
    dyn = b"".join(struct.pack("<qQ", 1, x) for x in offs) + struct.pack("<qQ", 0, 0)
    ph_off, ph_num = 64, 2
    dyn_off = ph_off + 56 * ph_num
    dynstr_off = dyn_off + len(dyn)
    shstr_off = dynstr_off + len(dynstr)
    sh_off = shstr_off + len(shstr)
    sh_off += (-sh_off) % 8
    hdr = bytearray(64)
    hdr[0:4] = b"\x7fELF"
    hdr[4], hdr[5], hdr[6] = 2, 1, 1
    struct.pack_into("<HHIQQQIHHHHHH", hdr, 16, 3, 183, 1, 0, ph_off, sh_off, 0, 64, 56, ph_num, 64, 3, 2)
    ph = struct.pack("<IIQQQQQQ", 1, 5, 0, 0, 0, sh_off, sh_off, align)
    ph += struct.pack("<IIQQQQQQ", 2, 6, dyn_off, 0, 0, len(dyn), len(dyn), 8)
    body = bytes(hdr) + ph + dyn + dynstr + shstr
    body += b"\0" * (sh_off - len(body))
    sh = bytes(64)
    sh += struct.pack("<IIQQQQIIQQ", 1, 3, 0, 0, dynstr_off, len(dynstr), 0, 0, 1, 0)
    sh += struct.pack("<IIQQQQIIQQ", 9, 3, 0, 0, shstr_off, len(shstr), 0, 0, 1, 0)
    return body + sh


class CheckTests(unittest.TestCase):
    def test_xmltree_parses_the_launcher_alias(self):
        root = check.parse_xmltree(XMLTREE)
        nodes = list(check.walk(root))
        alias = next(n for n in nodes if n["tag"] == "activity-alias")
        self.assertEqual(alias["attrs"]["name"], "dev.dioxus.main.MainActivity")
        self.assertEqual(alias["attrs"]["targetActivity"], "dev.veylo.nativeapp.VeyloActivity")
        self.assertEqual([c["tag"] for c in alias["children"]], ["meta-data", "intent-filter"])
        app = next(n for n in nodes if n["tag"] == "application")
        self.assertEqual(app["attrs"]["allowBackup"], "false")
        self.assertIn("banner", app["attrs"])
        manifest = next(n for n in nodes if n["tag"] == "manifest")
        self.assertEqual(manifest["attrs"]["package"], "dev.veylo.dx")

    def write_apk(self, tmp, abi="arm64-v8a", extra=(), xmltree=XMLTREE, align=True):
        apk = os.path.join(tmp, "a.apk")
        with zipfile.ZipFile(apk, "w") as z:
            z.writestr("AndroidManifest.xml", b"x", compress_type=zipfile.ZIP_DEFLATED)
            z.writestr("resources.arsc", b"x", compress_type=zipfile.ZIP_STORED)
            z.writestr("classes.dex", b"dex\nLdev/veylo/nativeapp/VeyloAccount;", compress_type=zipfile.ZIP_DEFLATED)
            z.writestr("res/mipmap-xxxhdpi-v4/ic_launcher.png", b"png")
            z.writestr("assets/licenses/LICENSE", b"mit")
            for name in extra:
                z.writestr(name, b"x")
            # zipalign -P 16: pad the local header's extra field so the data starts on a 16 KB boundary.
            name = f"lib/{abi}/libveylo.so"
            header_at = z.fp.tell()
            pad = (-(header_at + 30 + len(name))) % 16384 if align else 1
            info = zipfile.ZipInfo(name)
            info.compress_type = zipfile.ZIP_STORED
            info.extra = b"\0" * pad if pad >= 4 or pad == 0 else b"\0" * (pad + 16384)
            z.writestr(info, tiny_elf64(("libc.so", "liblog.so")) + b"Veylo/0.15.0 (+x)")
        for name, text in (("b.txt", BADGING), ("x.txt", xmltree)):
            Path(tmp, name).write_text(text)
        return apk

    def apk_kwargs(self, tmp):
        return dict(abi="arm64-v8a", version="0.15.0", code="1500", badging_file=os.path.join(tmp, "b.txt"),
                    xmltree_file=os.path.join(tmp, "x.txt"), licences=["LICENSE"],
                    classes=["dev/veylo/nativeapp/VeyloAccount"], must_contain=["Veylo/0.15.0 (+"])

    def test_apk_accepts_a_good_package(self):
        with tempfile.TemporaryDirectory() as tmp:
            apk = self.write_apk(tmp)
            check.apk(apk, **self.apk_kwargs(tmp))

    def test_apk_refuses_stray_files_misalignment_and_lost_alias(self):
        with tempfile.TemporaryDirectory() as tmp:
            apk = self.write_apk(tmp, extra=["lib/x86_64/libveylo.so"])
            with self.assertRaises(SystemExit):
                check.apk(apk, **self.apk_kwargs(tmp))
        with tempfile.TemporaryDirectory() as tmp:
            apk = self.write_apk(tmp, extra=["kotlin/kotlin.kotlin_builtins"])
            with self.assertRaises(SystemExit):
                check.apk(apk, **self.apk_kwargs(tmp))
        with tempfile.TemporaryDirectory() as tmp:
            apk = self.write_apk(tmp, align=False)
            with self.assertRaises(SystemExit):
                check.apk(apk, **self.apk_kwargs(tmp))
        with tempfile.TemporaryDirectory() as tmp:
            apk = self.write_apk(tmp, xmltree=XMLTREE.replace("LEANBACK_LAUNCHER", "HOME"))
            with self.assertRaises(SystemExit):
                check.apk(apk, **self.apk_kwargs(tmp))
        with tempfile.TemporaryDirectory() as tmp:
            # Android 12+ would copy the store, keys and all, to the next phone: refused.
            apk = self.write_apk(tmp, xmltree=XMLTREE.replace("dataExtractionRules", "something"))
            with self.assertRaises(SystemExit):
                check.apk(apk, **self.apk_kwargs(tmp))
        with tempfile.TemporaryDirectory() as tmp:
            # lib_name only on the activity, not on the alias the launcher starts: refused.
            broken = XMLTREE.split("          E: activity-alias")
            alias = broken[1].replace('"android.app.lib_name"', '"something.else"')
            apk = self.write_apk(tmp, xmltree=broken[0] + "          E: activity-alias" + alias)
            with self.assertRaises(SystemExit):
                check.apk(apk, **self.apk_kwargs(tmp))
        with tempfile.TemporaryDirectory() as tmp:
            apk = self.write_apk(tmp)
            Path(tmp, "b.txt").write_text(BADGING.replace("1500", "1"))
            with self.assertRaises(SystemExit):
                check.apk(apk, **self.apk_kwargs(tmp))

    def test_elf_needed_and_alignment(self):
        info = check.elf_info(tiny_elf64(("libc.so", "libandroid.so"), 0x4000))
        self.assertEqual(info["needed"], ["libc.so", "libandroid.so"])
        self.assertEqual(info["load_align"], [0x4000])
        with tempfile.TemporaryDirectory() as tmp:
            p = os.path.join(tmp, "libveylo.so")
            Path(p).write_bytes(tiny_elf64(("libc.so", "libc++_shared.so"), 0x1000))
            with self.assertRaises(SystemExit):
                check.elf(p, needed=["libc.so"])
            with self.assertRaises(SystemExit):
                check.elf(p, page_align=0x4000)

    def test_tree_is_exact(self):
        with tempfile.TemporaryDirectory() as tmp:
            os.makedirs(os.path.join(tmp, "veylo/icons"))
            for f in ("veylo/veylo", "veylo/icons/veylo.png"):
                Path(tmp, f).write_bytes(b"x")
            check.tree(tmp, ["veylo/veylo", "veylo/icons/veylo.png"])
            Path(tmp, "veylo/HANDOFF.md").write_bytes(b"notes")
            with self.assertRaises(SystemExit):
                check.tree(tmp, ["veylo/veylo", "veylo/icons/veylo.png"])

    def test_privacy_finds_home_paths_lan_addresses_and_secrets(self):
        self.assertEqual(check.home_paths(b"x/home/someone/src/veylo\0"), "/home/")
        self.assertIsNone(check.home_paths(b"/home/runner/work\0"))
        self.assertEqual(check.home_paths("C:\\Users\\someone\\x".encode("utf-16-le")), "C:\\Users\\")
        self.assertTrue(check.LAN.search(b"adb connect 10.11.12.13:4321"))
        self.assertFalse(check.LAN.search(b"127.0.0.1:8080 and version 10.0.1"))
        env = {"GITHUB_ACTIONS": "true", "GH_TOKEN": "ghs_secretsecretsecret", "XDG_DATA_HOME": "/nonexistent"}
        with tempfile.TemporaryDirectory() as tmp, mock.patch.dict(os.environ, env, clear=False):
            Path(tmp, "ok.txt").write_text("fine")
            check.privacy(tmp)
            Path(tmp, "veylo").write_bytes(b"\0ghs_secretsecretsecret\0")
            with self.assertRaises(SystemExit):
                check.privacy(tmp)
        with tempfile.TemporaryDirectory() as tmp, mock.patch.dict(os.environ, env, clear=False):
            Path(tmp, "veylo").write_bytes(b"\0http://172.16.31.32:1234/\0")
            with self.assertRaises(SystemExit):
                check.privacy(tmp)

    def test_run_version_and_signing_block(self):
        with tempfile.TemporaryDirectory() as tmp:
            exe = os.path.join(tmp, "veylo")
            Path(exe).write_text("#!/bin/sh\n[ -z \"$DISPLAY\" ] && [ -n \"$VEYLO_DX_DATA\" ] && echo \"Veylo 0.15.0\"\n")
            os.chmod(exe, 0o755)
            check.run_version(exe, "0.15.0")
            with self.assertRaises(SystemExit):
                check.run_version(exe, "0.15.1")
            with self.assertRaises(SystemExit):
                check.run_version(exe, "0.15")
            apk = os.path.join(tmp, "a.apk")
            with zipfile.ZipFile(apk, "w") as z:
                z.writestr("classes.dex", b"x")
            with self.assertRaises(SystemExit):
                check.signed_apk([apk])
            data = Path(apk).read_bytes()
            cd = data.index(b"PK\x01\x02")
            block = b"\0" * 24 + b"APK Sig Block 42"
            eocd = data.rindex(b"PK\x05\x06")
            new_eocd = bytearray(data[eocd:])
            struct.pack_into("<I", new_eocd, 16, cd + len(block))
            Path(apk).write_bytes(data[:cd] + block + data[cd:eocd] + bytes(new_eocd))
            check.signed_apk([apk])

    def test_pe_reads_imports_of_a_real_dll_when_fetched(self):
        dll = Path(__file__).resolve().parents[2] / "apps/veylo/picks-ai/windows-x64/onnxruntime.dll"
        if not dll.is_file():
            self.skipTest("picks-ai windows-x64 not fetched")
        info = check.pe_info(dll.read_bytes())
        self.assertIn("KERNEL32.dll", info["imports"])
        self.assertEqual(info["machine"], 0x8664)


if __name__ == "__main__":
    unittest.main()
