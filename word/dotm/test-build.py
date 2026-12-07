#!/usr/bin/env python3
"""scripts/build-word-dotm.py のテスト（Word なしで回る分。実機の Word での確認は word/dotm/e2e/run.sh）。
  python3 word/dotm/test-build.py
Word for Mac の落とし穴を lint が止めること・生成物が読み戻せて決定論的であることを確かめる。"""
import importlib.util
import os
import random
import re
import shutil
import sys
import tempfile
import tomllib
import zipfile

sys.dont_write_bytecode = True  # scripts/__pycache__ を作らない
ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
spec = importlib.util.spec_from_file_location("bwd", os.path.join(ROOT, "scripts", "build-word-dotm.py"))
B = importlib.util.module_from_spec(spec)
spec.loader.exec_module(B)

failed = 0


def check(name, ok, detail=""):
    global failed
    print(("ok   " if ok else "FAIL ") + name + ("" if ok else "  :: " + str(detail)))
    if not ok:
        failed += 1


def lint_error(mods, ui=""):
    try:
        B.lint(mods, ui)
        return ""
    except ValueError as e:
        return str(e)


def eval_vba_str(expr):
    """ORStrings が生成した 's = ... & ChrW(n) & "..."' の右辺を Python で評価する。式の形（ChrW(n) と "…" の & 連結）でなければ ValueError。
    ChrW は UTF-16 の単位（0〜65535 の外は ValueError）= サロゲートの組は最後に UTF-16 として繋ぐ（組にならない片方は ValueError）"""
    tok = r'ChrW\(\d+\)|"(?:[^"]|"")*"'
    if not re.fullmatch(r"(?:%s)(?: & (?:%s))*" % (tok, tok), expr):
        raise ValueError("ORStr の式の形ではない: " + expr)
    units = []
    for t in re.findall(tok, expr):
        if t.startswith("ChrW("):
            u = int(t[5:-1])
            if not 0 <= u <= 0xFFFF:
                raise ValueError("ChrW(%d) は UTF-16 の単位の外" % u)
            units.append(u)
        else:
            for ch in t[1:-1].replace('""', '"'):
                units.append(ord(ch))
    return b"".join(u.to_bytes(2, "little") for u in units).decode("utf-16-le")


def run_orstr(module):
    """生成された ORStrings モジュールを読んで ORStr(n) の値の表 {n: 文字列} を返す（行の並びを厳しく読む = 1 行でも
    欠けたり形が崩れたりすれば ValueError）。振り分け（If n <= K Then ORStr = ORStrPartG(n)）・Select Case・戻り値の代入まで辿る。
    同じ番号の Case が 2 度あれば ValueError（VBA の Select Case は最初に一致した方を返す = 後の方は死んだ行）"""
    lines = [l for l in module.split("\n") if l.strip() and not l.lstrip().startswith("'")]
    pos = [0]

    def take(pattern):
        if pos[0] >= len(lines):
            raise ValueError("途中で終わった（期待: %s）" % pattern)
        m = re.fullmatch(pattern, lines[pos[0]])
        if not m:
            raise ValueError("%d 行目（コメント・空行を除く）: %r が %s に合わない" % (pos[0] + 1, lines[pos[0]], pattern))
        pos[0] += 1
        return m

    def peek(pattern):
        return pos[0] < len(lines) and re.fullmatch(pattern, lines[pos[0]])

    take(r"Option Explicit")
    take(r"Public Function ORStr\(ByVal n As Long\) As String")
    bounds = []  # [(K, G)]
    while peek(r"    (If|ElseIf) n <= \d+ Then"):
        m = take(r"    (If|ElseIf) n <= (\d+) Then")
        if (m.group(1) == "If") != (not bounds):
            raise ValueError("振り分けの If / ElseIf の順が崩れている")
        g = take(r"        ORStr = ORStrPart(\d+)\(n\)")
        bounds.append((int(m.group(2)), int(g.group(1))))
    take(r"    End If")
    take(r"End Function")
    parts, seen = {}, set()
    while pos[0] < len(lines):
        g = int(take(r"Private Function ORStrPart(\d+)\(ByVal n As Long\) As String").group(1))
        take(r"    Dim s As String")
        take(r"    Select Case n")
        cases = {}
        while peek(r"    Case \d+"):
            n = int(take(r"    Case (\d+)").group(1))
            if n in seen:
                raise ValueError("Case %d が 2 度ある" % n)
            seen.add(n)
            first = take(r"        s = (?!s & )(.*)").group(1)
            val = eval_vba_str(first)
            while peek(r"        s = s & .*"):
                val += eval_vba_str(take(r"        s = s & (.*)").group(1))
            cases[n] = val
        take(r"    End Select")
        take(r"    ORStrPart%d = s" % g)
        take(r"End Function")
        parts[g] = cases
    table, lo = {}, 0
    for k, g in bounds:
        for n, v in parts.get(g, {}).items():
            if not lo < n <= k:
                raise ValueError("Case %d が ORStrPart%d（%d < n <= %d）に振り分けられない" % (n, g, lo, k))
            table[n] = v
        lo = k
    return table


def orstr_table(modules, e2e):
    """生成物の ORStrings（B.build が組み込んだモジュール）を run_orstr で読み、期待値と比べる材料を返す: (表, 期待, 読めない理由)。
    期待値 = 生成器と同じ前処理（試験用の口の塊の扱い → B.preprocess を同じ順で）で集めた文字列"""
    dotm = os.path.join(ROOT, "word", "dotm")
    paths = [os.path.join(dotm, f) for f in sorted(os.listdir(dotm)) if f.endswith(".bas")]
    if e2e:
        paths += [os.path.join(dotm, "e2e", f) for f in sorted(os.listdir(os.path.join(dotm, "e2e"))) if f.endswith(".bas")]
    strings = B.Strings()
    for path in paths:
        fn = os.path.basename(path)
        B.preprocess(fn, B.strip_e2e(fn, open(path, encoding="utf-8").read(), e2e), strings)
    try:
        table, why = run_orstr(dict(modules).get("ORStrings", "")), ""
    except ValueError as e:
        table, why = {}, str(e)
    return table, {i + 1: v for i, v in enumerate(strings.items)}, why


def check_orstr(name, table, want, why):
    check(name, not why and table == want and len(want) > 0,
          why or [(n, want.get(n), table.get(n)) for n in sorted(set(want) | set(table)) if want.get(n) != table.get(n)][:3])


def build_error(src_dir, **kw):
    """写しの word/dotm からビルドして ValueError の文言を返す（通れば ""）"""
    try:
        B.build(os.path.join(src_dir, "out.dotm"), src_dir=src_dir, **kw)
        return ""
    except ValueError as e:
        return str(e)


CARGO_VERSION = tomllib.load(open(os.path.join(ROOT, "Cargo.toml"), "rb"))["workspace"]["package"]["version"]

# ---- OVBA 圧縮の往復（乱数・繰り返し・チャンク境界） ----
rnd = random.Random(7)
samples = [b"", b"a", b"abc" * 3000, bytes(rnd.randrange(256) for _ in range(8192))]
src = open(os.path.join(ROOT, "word", "dotm", "ORDoc.bas"), "rb").read()
samples += [src[:n] for n in (4095, 4096, 4097, 8192, len(src))]
check("ovba compress roundtrip", all(B.ovba_decompress(B.ovba_compress(s)) == s for s in samples if s))

# ---- 本番ビルド: 読み戻し・決定論・中身 ----
with tempfile.TemporaryDirectory() as tmp:
    a, b = os.path.join(tmp, "a.dotm"), os.path.join(tmp, "b.dotm")
    modules, _ = B.build(a)
    B.build(b)
    check("deterministic bytes", open(a, "rb").read() == open(b, "rb").read())
    srcs = B.check(a, modules)
    joined = "".join(srcs.values())
    check("compiled sources are ASCII without \\ and ~", all(32 <= ord(c) < 127 or c in "\r\n\t" for c in joined) and "\\" not in joined and "~" not in joined)
    check("project name differs from file name", B.PROJECT != "OpenRef", B.PROJECT)
    with zipfile.ZipFile(a) as z:
        vbadata = z.read("word/vbaData.xml").decode()
        ui = z.read("customUI/customUI14.xml").decode()
        dirs = B.ovba_decompress(B.cfb_read(z.read("word/vbaProject.bin"))["VBA/dir"])
    check("vbaData lists AutoExec", ('wne:macroName="%s"' % (B.PROJECT + ".ORRibbon.AutoExec").upper()) in vbadata, vbadata)
    check("ribbon tab after References", 'insertAfterMso="TabReferences"' in ui)
    check("production build has no E2E constant", b"OPENREF_E2E" not in dirs)
    # 生成物の ORStrings の ORStr(n) が元の文字列に戻る（製品と E2E で番号は違ってよい = それぞれの中で閉じている）
    table, want, why = orstr_table(modules, False)
    check_orstr("built ORStrings module returns the source strings", table, want, why)
    # 手書きの期待値（生成器の関数を通さない）: ソースの .bas の実在のリテラル → 実行時の文字列。
    # ソースの文言を変えて落ちたら、その行のリテラルと実行時の文字列（VBA の "" は " 1 つ）を書き直す
    for fn, literal, runtime in [
        ("ORIpc.bas", '"\\"""', '\\"'),  # JStr: "" を含む + \
        ("ORIpc.bas", '"\\\\"', "\\\\"),  # JStr: \ が 2 つ
        ("ORCmd.bas", '"文書を開いてから実行してください。"', "文書を開いてから実行してください。"),  # RunCmd: 非 ASCII
    ]:
        in_src = literal in open(os.path.join(ROOT, "word", "dotm", fn), encoding="utf-8").read()
        check("source literal %s %s is ORStr of %r at run time" % (fn, literal, runtime), in_src and runtime in table.values(),
              ("生成物の ORStrings を読めない: " + why) if why else
              ("" if in_src else "ソースにこのリテラルが無い。") + "ソースの文言が変わったなら、ここのリテラルと期待値を書き直す")
    # サロゲートの組（ソースに BMP の外の字は無い = 合成の入力で生成器の関数を通す）
    syn = B.Strings()
    syn.ref("x\U0001F600y")
    syn_mod = syn.module()
    try:
        syn_table = run_orstr(syn_mod)
    except ValueError as e:
        syn_table = str(e)
    check("a non-BMP character round-trips through ORStr as a surrogate pair", syn_table == {1: "x\U0001F600y"} and "ChrW(55357) & ChrW(56832)" in syn_mod, syn_table)
    broken = syn_mod.replace("ChrW(55357) & ", "", 1)
    check("mutation applied (half of the pair dropped)", broken != syn_mod)
    try:
        run_orstr(broken)
        check("run_orstr rejects half of a surrogate pair", False)
    except ValueError:
        check("run_orstr rejects half of a surrogate pair", True)
    # E2E ビルドは定数と E2E モジュールを持つ
    e = os.path.join(tmp, "e.dotm")
    emods, _ = B.build(e, e2e=True)
    with zipfile.ZipFile(e) as z:
        edir = B.ovba_decompress(B.cfb_read(z.read("word/vbaProject.bin"))["VBA/dir"])
    check("e2e build has the constant and the E2E module", b"OPENREF_E2E = 1" in edir and "E2E" in [n for n, _ in emods])
    esrcs = B.check(e, emods)
    check_orstr("e2e build: ORStrings module returns the source strings", *orstr_table(emods, True))
    # 試験用の口: 製品のビルドのソース（読み戻した物）には無い・E2E のビルドには #If の塊ごとある
    prod_hits = [(n, w) for n, src in srcs.items() for w in ("OR_Test", "E2E.RunAll", "OPENREF_E2E") if w in src]
    check("production sources have no OR_Test / E2E.RunAll / OPENREF_E2E", not prod_hits, prod_hits)
    want_e2e = [("ORCmd", "Public Sub OR_TestBegin"), ("ORIpc", "Public Sub OR_TestSetBase"), ("ORIpc", "Public Sub OR_TestSetTmp"),
                ("ORRibbon", "E2E.RunAll"), ("ORCmd", "#If OPENREF_E2E Then"), ("ORRibbon", "#If OPENREF_E2E Then")]
    missing = [(n, w) for n, w in want_e2e if w not in esrcs.get(n, "")]
    check("e2e sources keep the test hooks inside #If OPENREF_E2E", not missing, missing)
    # 版 = Cargo.toml の [workspace.package] version（ソースの "dev" は生成物に残らない）
    vline = 'Public Const OR_VERSION As String = "%s"' % CARGO_VERSION
    check("OR_VERSION is the Cargo.toml version in both builds (%s)" % CARGO_VERSION,
          vline in srcs.get("ORCmd", "") and vline in esrcs.get("ORCmd", ""),
          [l for l in (srcs.get("ORCmd", "") + esrcs.get("ORCmd", "")).splitlines() if "OR_VERSION As String" in l])
    check("source keeps OR_VERSION = \"dev\" and the build does not", 'OR_VERSION As String = "dev"' in open(os.path.join(ROOT, "word", "dotm", "ORCmd.bas"), encoding="utf-8").read()
          and '"dev"' not in srcs.get("ORCmd", "") and '"dev"' not in esrcs.get("ORCmd", ""))

# ---- 試験用の口の塊（#If OPENREF_E2E Then 〜 #End If）と版の差し替え ----
def strip_error(text, e2e=False):
    try:
        B.strip_e2e("X.bas", text, e2e)
        return ""
    except ValueError as e:
        return str(e)


blk = "Option Explicit\nPublic Sub A()\nEnd Sub\n#If OPENREF_E2E Then\nPublic Sub OR_TestX()\nEnd Sub\n#End If\nPublic Sub B()\nEnd Sub\n"
check("strip_e2e drops the block in the production build", B.strip_e2e("X.bas", blk, False) == "Option Explicit\nPublic Sub A()\nEnd Sub\nPublic Sub B()\nEnd Sub\n",
      repr(B.strip_e2e("X.bas", blk, False)))
check("strip_e2e keeps the block in the e2e build", B.strip_e2e("X.bas", blk, True) == blk)
check("strip_e2e stops at #Else inside the block", "#Else" in strip_error(blk.replace("End Sub\n#End If", "End Sub\n#Else\nPublic Sub Y()\nEnd Sub\n#End If")))
check("strip_e2e stops at #ElseIf inside the block", "#Else" in strip_error(blk.replace("End Sub\n#End If", "End Sub\n#ElseIf Mac Then\n#End If"), True))
check("strip_e2e stops at a nested #If", "#If" in strip_error(blk.replace("Public Sub OR_TestX()", "#If Mac Then\nPublic Sub OR_TestX()").replace("End Sub\n#End If", "End Sub\n#End If\n#End If")))
check("strip_e2e stops at a block without #End If", "#End If" in strip_error(blk.replace("#End If\n", "")))
check("strip_e2e stops at #EndIf (no space) inside the block", "#End If" in strip_error(blk.replace("#End If", "#EndIf")))
outer = "Option Explicit\n#If Mac Then\n#If OPENREF_E2E Then\nSub OR_TestX()\nEnd Sub\n#EndIf\nSub Product()\nEnd Sub\n#End If\n"
check("strip_e2e stops at #EndIf inside an outer #If (does not drop the product code after it)", "#End If" in strip_error(outer),
      repr(B.strip_e2e("X.bas", outer, False)) if not strip_error(outer) else "")
check("strip_e2e accepts #End If with other case and spacing", B.strip_e2e("X.bas", blk.replace("#End If", "#end   if"), False) == B.strip_e2e("X.bas", blk, False))
check("strip_e2e stops at another form of OPENREF_E2E", "OPENREF_E2E" in strip_error(blk.replace("#If OPENREF_E2E Then", "#If Not OPENREF_E2E Then")))
with tempfile.TemporaryDirectory() as tmp:
    src0 = os.path.join(tmp, "dotm")
    shutil.copytree(os.path.join(ROOT, "word", "dotm"), src0)
    cmd = open(os.path.join(src0, "ORCmd.bas"), encoding="utf-8").read()
    vsrc = 'Public Const OR_VERSION As String = "dev"\n'
    check("copied source builds (control)", build_error(src0) == "" and build_error(src0, e2e=True) == "", build_error(src0))
    check("build stops with no OR_VERSION line", "OR_VERSION" in (open(os.path.join(src0, "ORCmd.bas"), "w", encoding="utf-8").write(cmd.replace(vsrc, "")) and build_error(src0)))
    check("build stops with two OR_VERSION lines", "OR_VERSION" in (open(os.path.join(src0, "ORCmd.bas"), "w", encoding="utf-8").write(cmd.replace(vsrc, vsrc + vsrc)) and build_error(src0)))
    open(os.path.join(src0, "ORCmd.bas"), "w", encoding="utf-8").write(cmd)
    ipc = open(os.path.join(src0, "ORIpc.bas"), encoding="utf-8").read()
    bad = ipc.replace("    gTmp = dirPath\nEnd Sub\n#End If", "    gTmp = dirPath\nEnd Sub\n#Else\n#End If", 1)
    check("mutation applied (#Else in the ORIpc block)", bad != ipc)
    open(os.path.join(src0, "ORIpc.bas"), "w", encoding="utf-8").write(bad)
    check("build stops at #Else inside a test-hook block (production and e2e)", "#Else" in build_error(src0) and "#Else" in build_error(src0, e2e=True))
    # 塊の中の非 ASCII の文字列: 製品の ORStrings には入らない（塊は文字列の抜き出しより前に落ちる）・E2E には入る
    mark = "試験用の口だけの文言"
    marked = ipc.replace("Public Sub OR_TestSetTmp(ByVal dirPath As String)\n", "Public Sub OR_TestMark()\n    gTmp = \"%s\"\nEnd Sub\nPublic Sub OR_TestSetTmp(ByVal dirPath As String)\n" % mark, 1)
    check("mutation applied (non-ASCII literal in the ORIpc block)", marked != ipc)
    open(os.path.join(src0, "ORIpc.bas"), "w", encoding="utf-8").write(marked)
    try:
        pv = set(run_orstr(dict(B.build(os.path.join(tmp, "p.dotm"), src_dir=src0)[0]).get("ORStrings", "")).values())
        ev = set(run_orstr(dict(B.build(os.path.join(tmp, "e.dotm"), src_dir=src0, e2e=True)[0]).get("ORStrings", "")).values())
        why = ""
    except ValueError as e:
        pv, ev, why = set(), set(), str(e)
    check("a test-hook block's string is not in the production ORStrings but is in the e2e one", not why and mark not in pv and mark in ev, why)
    open(os.path.join(src0, "ORIpc.bas"), "w", encoding="utf-8").write(ipc)
    # 版が読めない Cargo.toml（ROOT を差し替えて読ませる）
    root = B.ROOT
    try:
        os.makedirs(os.path.join(tmp, "badroot"))
        open(os.path.join(tmp, "badroot", "Cargo.toml"), "w").write('[workspace]\nmembers = []\n')
        B.ROOT = os.path.join(tmp, "badroot")
        check("build stops when Cargo.toml has no [workspace.package] version", "Cargo.toml" in build_error(src0))
        # 版の形でない版（VBA の文字列を壊す " や非 ASCII）。TOML としては正しい
        for label, toml_value in [("a double quote", '"5.3.0\\""'), ("non-ASCII", '"5.3.0-\u00e9"')]:
            open(os.path.join(tmp, "badroot", "Cargo.toml"), "w", encoding="utf-8").write('[workspace]\nmembers = []\n[workspace.package]\nversion = %s\n' % toml_value)
            check("build stops when the Cargo.toml version has %s" % label, "版の形" in build_error(src0), build_error(src0) or "built")
    finally:
        B.ROOT = root

# ---- lint（Word for Mac の落とし穴） ----
ok_mod = ("M", "Option Explicit\nPublic Sub Foo()\nEnd Sub\n")
check("lint passes a clean module", lint_error([ok_mod]) == "")
check("lint rejects backslash in code", "\\" in lint_error([("M", "Option Explicit\nPublic Function F() As Long\n    F = 7 \\ 2\nEnd Function\n")]))
check("lint rejects missing Option Explicit", "Option Explicit" in lint_error([("M", "Public Sub Foo()\nEnd Sub\n")]))
check("lint rejects Declare without PtrSafe", "PtrSafe" in lint_error([("M", 'Option Explicit\nPrivate Declare Function f Lib "x" () As Long\n')]))
check("lint rejects duplicate Public names", "重複" in lint_error([ok_mod, ("N", "Option Explicit\nPublic Sub Foo()\nEnd Sub\n")]))
check("lint rejects a missing ribbon callback", "Bar" in lint_error([ok_mod], '<button onAction="Bar"/>'))
check("lint rejects a callback with the wrong signature", "IRibbonControl" in lint_error([ok_mod], '<button onAction="Foo"/>'))
# シェルの命令は ShQ / ShNum を通す（素で埋めた値は単一引用符や改行で引用が破れる）
def shell_mod(line):
    return ("M", "Option Explicit\nPublic Sub Foo()\n    Dim out As String, code As Long, p As String\n    " + line + "\nEnd Sub\n")


check("lint passes RunShell built from literals and ShQ / ShNum",
      lint_error([shell_mod('out = RunShell("/usr/bin/curl -m " & ShNum(5) & " " & ShQ(BaseUrl() & p) & " 2>&1", code)')]) == "")
check("lint rejects a raw value in RunShell", "ShQ" in lint_error([shell_mod("out = RunShell(\"/usr/bin/open -a '\" & p & \"' 2>&1\", code)")]))
check("lint rejects a raw number in RunShell", "ShQ" in lint_error([shell_mod('out = RunShell("/usr/bin/curl -m " & 5 & " x", code)')]))
check("lint rejects a command built in a variable", "ShQ" in lint_error([shell_mod("out = RunShell(p, code)")]))
check("lint rejects popen outside RunShell", "popen" in lint_error([shell_mod('out = popen(p, "r")')]))
check("lint rejects MacScript / AppleScriptTask / Shell",
      all("MacScript" in lint_error([shell_mod(l)]) for l in ("out = MacScript(p)", 'out = AppleScriptTask("a", "b", p)', "code = Shell(p)")))
# 対照: 今の ORIpc は通る・値を '…' で包んで素で埋める形にした写しは止まる
ipc_src = open(os.path.join(ROOT, "word", "dotm", "ORIpc.bas"), encoding="utf-8").read()
check("lint passes the current ORIpc (control)", lint_error([("ORIpc", B.preprocess("ORIpc.bas", ipc_src, B.Strings()))]) == "")
old_ipc = ipc_src.replace("\" & ShQ(BaseUrl() & path) & \"", "'\" & BaseUrl() & path & \"'", 1)
check("mutation applied", old_ipc != ipc_src)
check("lint rejects the unquoted form in ORIpc (mutation)", "ShQ" in lint_error([("ORIpc", B.preprocess("ORIpc.bas", old_ipc, B.Strings()))]))
try:
    B.preprocess("X.bas", 'Option Explicit\nPrivate Const A As String = "日本"\n', B.Strings())
    check("preprocess rejects non-ASCII Const", False)
except ValueError:
    check("preprocess rejects non-ASCII Const", True)
st = B.Strings()
out = B.preprocess("X.bas", 'Option Explicit\n\' 日本語のコメント\nx = "a\\b" & "c~d" & "日本" \' 末尾のコメント\n', st)
check("preprocess moves \\ ~ and non-ASCII literals to ORStr and drops non-ASCII comments",
      out == 'Option Explicit\n\nx = ORStr(1) & ORStr(2) & ORStr(3)\n' and st.items == ["a\\b", "c~d", "日本"], repr(out))

print("FAILED: %d" % failed if failed else "all passed")
sys.exit(1 if failed else 0)
