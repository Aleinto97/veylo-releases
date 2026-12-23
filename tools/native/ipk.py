#!/usr/bin/env python3
"""Pack a folder as a webOS package (.ipk): an `ar` archive of debian-binary, control.tar.gz and
data.tar.gz. The same input makes the same bytes.

  ipk.py <app folder with appinfo.json> <out.ipk>
"""
import gzip
import io
import json
import pathlib
import sys
import tarfile


# Every entry's time: a fixed one, so the same input makes the same bytes.
TIME = 1577836800


def tar(entries):
    """entries: (path, bytes or None for a folder, mode)."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as t:
        for name, data, mode in entries:
            # No "./" in front: the television refuses the package with it.
            info = tarfile.TarInfo(name)
            info.mode, info.mtime = mode, TIME
            if data is None:
                info.type = tarfile.DIRTYPE
                t.addfile(info)
            else:
                info.size = len(data)
                t.addfile(info, io.BytesIO(data))
    return gzip.compress(raw.getvalue(), 9, mtime=0)


def with_folders(files):
    seen, out = set(), []
    for name, data, mode in files:
        parts = name.split("/")
        for i in range(1, len(parts)):
            folder = "/".join(parts[:i])
            if folder not in seen:
                seen.add(folder)
                out.append((folder, None, 0o755))
        out.append((name, data, mode))
    return out


def ar(members):
    out = [b"!<arch>\n"]
    for name, data in members:
        out.append(f"{name:<16}{TIME:<12}{0:<6}{0:<6}{'100644':<8}{len(data):<10}`\n".encode())
        out.append(data + (b"\n" if len(data) % 2 else b""))
    return b"".join(out)


def pack(app: pathlib.Path) -> bytes:
    info = json.loads((app / "appinfo.json").read_text())
    app_id, version = info["id"], info["version"]
    main = app / info["main"]
    assert main.is_file(), f"no {main}"
    for icon in ("icon", "largeIcon"):
        assert (app / info[icon]).is_file(), f"no {info[icon]}"
    files, size = [], 0
    for path in sorted(p for p in app.rglob("*") if p.is_file()):
        data = path.read_bytes()
        size += len(data)
        name = path.relative_to(app).as_posix()
        mode = 0o755 if data[:4] == b"\x7fELF" else 0o644
        files.append((f"usr/palm/applications/{app_id}/{name}", data, mode))
    package = {"id": app_id, "version": version, "app": app_id}
    files.append(
        (f"usr/palm/packages/{app_id}/packageinfo.json", json.dumps(package, indent=2).encode(), 0o644)
    )
    control = (
        f"Package: {app_id}\nVersion: {version}\nSection: misc\nPriority: optional\n"
        f"Architecture: arm\nInstalled-Size: {size}\nMaintainer: Veylo <nobody@example.com>\n"
        f"Description: {info['title']}\nwebOS-Package-Format-Version: 2\n"
        "webOS-Packager-Version: x.y.x\n"
    )
    return ar(
        [
            ("debian-binary", b"2.0\n"),
            ("control.tar.gz", tar([("control", control.encode(), 0o644)])),
            ("data.tar.gz", tar(with_folders(files))),
        ]
    )


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    out = pathlib.Path(sys.argv[2])
    out.write_bytes(pack(pathlib.Path(sys.argv[1])))
    print(f"{out} {out.stat().st_size} bytes")
