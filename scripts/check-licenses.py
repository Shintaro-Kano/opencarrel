#!/usr/bin/env python3
"""Verify licenses of all Cargo (aarch64-apple-darwin) and npm dependencies offline.
Fails with exit code 1 if any GPL/LGPL/AGPL dependency is found in bundled/linked packages.
  --tarball <tar.gz>   only check that the release tarball carries LICENSE and THIRD-PARTY-NOTICES.md (same bytes as the repo)
  --self-test-tarball  exercise the tarball check on temporary tarballs
"""
import glob
import io
import json
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO = Path.home() / ".cargo" / "bin" / "cargo"

FORBIDDEN_TOKENS = ("GPL", "LGPL", "AGPL", "GENERAL PUBLIC LICENSE")  # 本物の LICENSE の見出しは略称を含まない


def check_cargo() -> list[str]:
    base_cmd = [
        str(CARGO if CARGO.exists() else "cargo"),
        "metadata",
        "--filter-platform",
        "aarch64-apple-darwin",
        "--format-version=1",
        "--locked",
    ]
    try:
        out = subprocess.check_output([*base_cmd[:2], "--offline", *base_cmd[2:]], cwd=ROOT, stderr=subprocess.DEVNULL)
    except subprocess.CalledProcessError:
        out = subprocess.check_output(base_cmd, cwd=ROOT)
    meta = json.loads(out)
    by_lic: dict[str, list[str]] = {}
    violations: list[str] = []
    for pkg in meta["packages"]:
        lic = pkg.get("license") or pkg.get("license_file") or "UNKNOWN"
        entry = f"{pkg['name']} {pkg['version']}"
        by_lic.setdefault(lic, []).append(entry)
        if any(tok in lic.upper() for tok in FORBIDDEN_TOKENS) or lic == "UNKNOWN":
            violations.append(f"cargo: {entry} -> {lic}")
    print(f"[cargo] checked {sum(len(v) for v in by_lic.values())} packages across {len(by_lic)} license expressions")
    for k, v in sorted(by_lic.items()):
        print(f"  {k}: {len(v)} pkg(s)")
    return violations


def check_npm() -> list[str]:
    patterns = [
        str(ROOT / "app/node_modules/*/package.json"),
        str(ROOT / "app/node_modules/@*/*/package.json"),
    ]
    files = sorted({p for pat in patterns for p in glob.glob(pat)})
    by_lic: dict[str, list[str]] = {}
    violations: list[str] = []
    for pj in files:
        data = json.loads(Path(pj).read_text(encoding="utf-8"))
        lic = str(data.get("license") or "UNKNOWN")
        entry = f"{data.get('name')} {data.get('version')}"
        by_lic.setdefault(lic, []).append(entry)
        if any(tok in lic.upper() for tok in FORBIDDEN_TOKENS) or lic == "UNKNOWN":
            violations.append(f"npm: {entry} -> {lic}")
    print(f"[npm] checked {len(files)} packages across {len(by_lic)} license expressions")
    for k, v in sorted(by_lic.items()):
        print(f"  {k}: {len(v)} pkg(s)")
    return violations


def check_pdfjs_assets() -> list[str]:
    """scripts/copy-pdf-assets.mjs が .app へ同梱する pdf.js の補助データ。pdfjs-dist の license(Apache-2.0)は
    中の部品(PDFium・OpenJPEG・qcms・Liberation・Foxit・Adobe の CMap・ICC プロファイル)を語らないので LICENSE を読む"""
    base = ROOT / "app/node_modules/pdfjs-dist"
    violations: list[str] = []
    files = 0
    for d in ("cmaps", "standard_fonts", "wasm", "iccs"):
        licenses = sorted((base / d).glob("LICENSE*"))
        if not licenses:
            violations.append(f"pdfjs-dist/{d}: LICENSE が無い")
        for p in licenses:
            files += 1
            text = p.read_text(encoding="utf-8", errors="replace").upper()
            if any(tok in text for tok in FORBIDDEN_TOKENS):
                violations.append(f"pdfjs-dist/{d}/{p.name} -> GPL 系の表記")
    print(f"[pdfjs assets] checked {files} license files")
    return violations


TARBALL_FILES = ("LICENSE", "THIRD-PARTY-NOTICES.md")


def check_tarball(path: Path, root: Path = ROOT) -> list[str]:
    """配布の tar の直下に LICENSE と THIRD-PARTY-NOTICES.md があり、repo の物と同じ中身であること"""
    violations: list[str] = []
    try:
        with tarfile.open(path, "r:gz") as tf:
            for name in TARBALL_FILES:
                try:
                    member = tf.getmember(name)
                except KeyError:
                    violations.append(f"tarball: {name} が無い")
                    continue
                f = tf.extractfile(member)
                if f is None or f.read() != (root / name).read_bytes():
                    violations.append(f"tarball: {name} の中身が repo の物と違う")
    except (OSError, tarfile.TarError) as e:
        violations.append(f"tarball: 読めない: {e}")
    print(f"[tarball] checked {path.name}: {len(TARBALL_FILES)} license files")
    return violations


def self_test_tarball() -> int:
    """正しい tar は通る・片方が無い / 中身が違う / 壊れた tar は落ちる"""

    def make(dirpath: Path, files: dict[str, bytes]) -> Path:
        p = dirpath / f"t{len(list(dirpath.iterdir()))}.tar.gz"
        with tarfile.open(p, "w:gz") as tf:
            for name, data in files.items():
                info = tarfile.TarInfo(name)
                info.size = len(data)
                tf.addfile(info, io.BytesIO(data))
        return p

    real = {n: (ROOT / n).read_bytes() for n in TARBALL_FILES}
    fails = 0
    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        cases = [
            ("both present", make(d, {**real, "VERSION": b"9.9.9\n"}), 0),
            ("LICENSE missing", make(d, {"THIRD-PARTY-NOTICES.md": real["THIRD-PARTY-NOTICES.md"]}), 1),
            ("NOTICES missing", make(d, {"LICENSE": real["LICENSE"]}), 1),
            ("LICENSE differs", make(d, {**real, "LICENSE": b"other"}), 1),
            ("nested only", make(d, {f"x/{n}": v for n, v in real.items()}), 2),
        ]
        broken = d / "broken.tar.gz"
        broken.write_bytes(b"not a tar")
        cases.append(("broken tarball", broken, 1))
        for name, path, want in cases:
            got = len(check_tarball(path))
            ok = got == want
            fails += 0 if ok else 1
            print(f"  {'ok  ' if ok else 'FAIL'} {name}: {got} violation(s), want {want}")
    print("tarball self-test:", "ok" if fails == 0 else f"{fails} failed")
    return 1 if fails else 0


def main() -> int:
    if len(sys.argv) >= 2 and sys.argv[1] == "--self-test-tarball":
        return self_test_tarball()
    if len(sys.argv) == 3 and sys.argv[1] == "--tarball":
        violations = check_tarball(Path(sys.argv[2]))
        for v in violations:
            print(f"  - {v}", file=sys.stderr)
        return 1 if violations else 0
    violations = check_cargo() + check_npm() + check_pdfjs_assets()
    if violations:
        print("\nLICENSE CHECK FAILED:", file=sys.stderr)
        for v in violations:
            print(f"  - {v}", file=sys.stderr)
        return 1
    print("\nOK: All Cargo and npm dependencies are compatible with MIT.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
