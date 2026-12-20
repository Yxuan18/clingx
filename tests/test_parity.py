"""Rust 核心与 Python 参考实现的对拍测试。

运行前先构建 Rust 二进制：./rust/build.sh
"""

import datetime
import io
import json
import os
import re
import stat
import subprocess
import sys
import tempfile
import unittest
import urllib.error
import urllib.parse
import urllib.request
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OLD_TS = 1768478400.0  # 2026-01-15 12:00 UTC
RUST_BIN = os.path.join(ROOT, "bin", "clingx")
PY_BIN = os.path.join(ROOT, "bin", "clingx-py")


def rust_built():
    if not os.path.exists(RUST_BIN):
        return False
    with open(RUST_BIN, "rb") as fh:
        head = fh.read(2)
    return head != b"#!"


@unittest.skipUnless(rust_built(), "Rust 二进制尚未构建（先运行 ./rust/build.sh）")
class ParityBase(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base = os.path.realpath(self.tmp.name)
        self.docs = os.path.join(self.base, "Docs")
        self.downloads = os.path.join(self.base, "Downloads")
        self.away = os.path.join(self.base, "Away")
        self.home = os.path.join(self.base, "Home")
        self.sec = os.path.join(self.base, "SEC")
        os.makedirs(self.docs)
        os.makedirs(self.downloads)
        os.makedirs(self.away)
        os.makedirs(self.home)
        os.makedirs(self.sec)
        files = {
            os.path.join(self.docs, "clinging-guide.txt"): "alpha beta gamma\n",
            os.path.join(self.docs, "Cling Notes.md"): "beta only\n",
            os.path.join(self.docs, "report_2026.pdf"): "alpha\n",
            os.path.join(self.docs, "draft-report.pdf"): "gamma\n",
            os.path.join(self.docs, "budget.xlsx"): "alpha 预算 2026\n",
            os.path.join(self.docs, "final report.txt"): "alpha beta\n",
            os.path.join(self.docs, "中文 笔记.txt"): "alpha 中文\n",
            os.path.join(self.downloads, "clg-setup.dmg"): "binary-ish\n",
            os.path.join(self.downloads, "old_alpha.txt"): "alpha old\n",
            os.path.join(self.away, "README.md"): "nothing here\n",
            os.path.join(self.home, "README.md"): "nothing here\n",
            os.path.join(self.sec, "CVE-2026-1234.pcap"): "pcap one\n",
            os.path.join(self.sec, "CVE-2026-5678.pcap"): "pcap two\n",
            os.path.join(self.sec, "notes.txt"): "noise\n",
        }
        for path, text in files.items():
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(text)
        os.utime(os.path.join(self.sec, "CVE-2026-1234.pcap"), (OLD_TS, OLD_TS))
        self.files = files
        self.dbtmp = tempfile.TemporaryDirectory()
        self.py_db = os.path.join(self.dbtmp.name, "py.sqlite")
        self.rs_db = os.path.join(self.dbtmp.name, "rs.bin")
        r1 = subprocess.run(
            [sys.executable, PY_BIN, "index", "build", "--db", self.py_db, "--root", self.base],
            capture_output=True, text=True,
        )
        self.assertEqual(r1.returncode, 0, r1.stderr)
        r2 = subprocess.run(
            [RUST_BIN, "index", "build", "--db", self.rs_db, "--root", self.base],
            capture_output=True, text=True,
        )
        self.assertEqual(r2.returncode, 0, r2.stderr)

    def tearDown(self):
        self.dbtmp.cleanup()
        self.tmp.cleanup()

    def run_search(self, binary, db, query, limit=200, deep=False, env=None, all_results=False,
                   offset=0, extra_args=None):
        args = [binary, "search", query, "--db", db, "--json"]
        if all_results:
            args.append("--all")
        else:
            if limit != 200:
                args += ["-n", str(limit)]
        if offset:
            args += ["--offset", str(offset)]
        if deep:
            args.append("--deep")
        if extra_args:
            args += list(extra_args)
        if binary == PY_BIN:
            args = [sys.executable] + args
        proc = subprocess.run(args, capture_output=True, text=True, env=env)
        self.assertEqual(proc.returncode, 0, f"{binary} {query!r}: {proc.stderr}")
        return json.loads(proc.stdout)

    def assert_same(self, query, limit=200, deep=False, all_results=False, offset=0):
        a = self.run_search(PY_BIN, self.py_db, query, limit, deep, all_results=all_results,
                            offset=offset)
        b = self.run_search(RUST_BIN, self.rs_db, query, limit, deep, all_results=all_results,
                            offset=offset)
        self.assertEqual(
            [r["path"] for r in a["results"]],
            [r["path"] for r in b["results"]],
            f"query={query!r} deep={deep}",
        )
        for x, y in zip(a["results"], b["results"]):
            self.assertEqual(x["name"], y["name"])
            self.assertEqual(x["is_dir"], y["is_dir"])
            self.assertEqual(x["size"], y["size"])
            self.assertAlmostEqual(x["mtime"], y["mtime"], places=3)
        self.assertEqual(a["count"], b["count"])
        self.assertEqual(a.get("total"), b.get("total"))
        self.assertEqual(a["query"], b["query"])
        self.assertEqual(a.get("warnings", []), b.get("warnings", []))
        self.assertIsInstance(b["elapsedMs"], (int, float))
        return b


class ParitySearchTests(ParityBase):
    @unittest.skipIf(hasattr(os, "geteuid") and os.geteuid() == 0, "root 忽略目录权限")
    def test_unreadable_directory_reuse(self):
        secret = os.path.join(self.base, "Secret")
        os.makedirs(secret)
        with open(os.path.join(secret, "inside.txt"), "w", encoding="utf-8") as fh:
            fh.write("hidden\n")
        builds = [
            ([sys.executable, PY_BIN, "index", "build", "--db", self.py_db, "--root", self.base], self.py_db),
            ([RUST_BIN, "index", "build", "--db", self.rs_db, "--root", self.base], self.rs_db),
        ]
        for args, _ in builds:
            proc = subprocess.run(args, capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
        with open(os.path.join(self.base, "visible2.txt"), "w", encoding="utf-8") as fh:
            fh.write("visible\n")
        os.chmod(secret, 0)
        try:
            for args, _ in builds:
                proc = subprocess.run(args, capture_output=True, text=True)
                self.assertEqual(proc.returncode, 0, proc.stderr)
            for binary, db in ((PY_BIN, self.py_db), (RUST_BIN, self.rs_db)):
                res = self.run_search(binary, db, "inside")
                self.assertEqual([r["name"] for r in res["results"]], ["inside.txt"])
                res = self.run_search(binary, db, "visible2")
                self.assertEqual([r["name"] for r in res["results"]], ["visible2.txt"])
        finally:
            os.chmod(secret, 0o700)

    def test_name_queries(self):
        queries = [
            "clg",
            "report",
            ".pdf !draft",
            f"in:{self.downloads}",
            f"in:{self.downloads} .pdf",
            f"in:{self.docs} report",
            f"in:{self.docs},{self.downloads} clg",
            "folder:docs",
            "file:clg",
            '"final report"',
            "'2026",
            "ext:txt;md",
            f"in:{self.docs} !clg",
            "中文",
            "clg-setup",
            "zzzznotfound",
        ]
        for q in queries:
            with self.subTest(q=q):
                self.assert_same(q)

    def test_empty_directory_with_sibling_prefix(self):
        folder = os.path.join(self.docs, "foo")
        os.makedirs(folder)
        for path in (os.path.join(folder, "child.txt"), os.path.join(self.docs, "foo.txt")):
            with open(path, "w", encoding="utf-8") as fh:
                fh.write("x\n")
        os.makedirs(os.path.join(self.docs, "really_empty"))
        for args in (
            [sys.executable, PY_BIN, "index", "build", "--db", self.py_db, "--root", self.base],
            [RUST_BIN, "index", "build", "--db", self.rs_db, "--root", self.base],
        ):
            proc = subprocess.run(args, capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
        res = self.assert_same("empty: folder:")
        self.assertEqual([r["name"] for r in res["results"]], ["really_empty"])

    def test_limit_and_empty(self):
        self.assert_same("clg", limit=1)
        self.assert_same("clg", limit=2)
        self.assert_same("", limit=5)
        self.assert_same("e", limit=3)

    def test_total_and_all(self):
        capped = self.assert_same("", limit=2)
        self.assertEqual(capped["count"], 2)
        self.assertGreater(capped["total"], 2)
        full = self.assert_same("", all_results=True)
        self.assertEqual(full["count"], full["total"])
        self.assertEqual(full["total"], capped["total"])
        self.assertGreater(full["count"], 2)
        page = self.assert_same("", all_results=True, offset=2)
        self.assertEqual(page["count"], full["count"] - 2)
        self.assertEqual(page["total"], full["total"])
        self.assertEqual([r["path"] for r in page["results"]],
                         [r["path"] for r in full["results"][2:]])
        for q in ("e", "dupe:", "中文"):
            with self.subTest(q=q):
                self.assert_same(q, limit=1)
                self.assert_same(q, all_results=True)

    def test_offset_pagination(self):
        full = self.assert_same("", all_results=True)
        self.assertGreater(full["total"], 5)
        for offset in (0, 1, 2, 5, full["total"] + 3):
            with self.subTest(offset=offset):
                a = self.run_search(PY_BIN, self.py_db, "", limit=3, offset=offset)
                b = self.run_search(RUST_BIN, self.rs_db, "", limit=3, offset=offset)
                expected = [r["path"] for r in full["results"][offset:offset + 3]]
                self.assertEqual([r["path"] for r in a["results"]], expected)
                self.assertEqual([r["path"] for r in b["results"]], expected)
                self.assertEqual(a["total"], full["total"])
                self.assertEqual(b["total"], full["total"])
                self.assertEqual(a["count"], b["count"])

    def test_content_options_cli(self):
        # --content-root 启用 deep 并限定根目录
        a = self.run_search(PY_BIN, self.py_db, "[alpha]", deep=True,
                            extra_args=["--content-root", self.docs])
        b = self.run_search(RUST_BIN, self.rs_db, "[alpha]", deep=True,
                            extra_args=["--content-root", self.docs])
        self.assertEqual([r["path"] for r in a["results"]], [r["path"] for r in b["results"]])
        self.assertTrue(any(r["path"].startswith(self.docs) for r in b["results"]))
        # --max-size 限制文件大小
        a = self.run_search(PY_BIN, self.py_db, f"in:{self.docs} [alpha]", deep=True,
                            extra_args=["--max-size", "1"])
        b = self.run_search(RUST_BIN, self.rs_db, f"in:{self.docs} [alpha]", deep=True,
                            extra_args=["--max-size", "1"])
        self.assertEqual(a["count"], 0)
        self.assertEqual(b["count"], 0)
        # --rg-arg 透传 ripgrep 参数
        extra = ["--rg-arg", "--glob", "--rg-arg", "*.md"]
        a = self.run_search(PY_BIN, self.py_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        b = self.run_search(RUST_BIN, self.rs_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        self.assertEqual([r["name"] for r in a["results"]], ["Cling Notes.md"])
        self.assertEqual([r["name"] for r in b["results"]], ["Cling Notes.md"])
        # --max-filesize 0 表示 0 字节上限，与 rg 一致
        extra = ["--rg-arg", "--max-filesize", "--rg-arg", "0"]
        a = self.run_search(PY_BIN, self.py_db, f"in:{self.docs} [alpha]", deep=True,
                            extra_args=extra)
        b = self.run_search(RUST_BIN, self.rs_db, f"in:{self.docs} [alpha]", deep=True,
                            extra_args=extra)
        self.assertEqual(a["count"], 0)
        self.assertEqual(b["count"], 0)
        # 多个 glob 最后一个匹配的规则生效（与 rg 一致）
        extra = ["--rg-arg", "--glob", "--rg-arg", "!*.md",
                 "--rg-arg", "--glob", "--rg-arg", "*.md"]
        a = self.run_search(PY_BIN, self.py_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        b = self.run_search(RUST_BIN, self.rs_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        self.assertEqual([r["name"] for r in a["results"]], ["Cling Notes.md"])
        self.assertEqual([r["name"] for r in b["results"]], ["Cling Notes.md"])
        # glob 中的单个 * 不跨越 '/'，** 可以跨越
        extra = ["--rg-arg", "--glob", "--rg-arg", "*/Docs/*.md"]
        a = self.run_search(PY_BIN, self.py_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        b = self.run_search(RUST_BIN, self.rs_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        self.assertEqual(a["count"], 0)
        self.assertEqual(b["count"], 0)
        extra = ["--rg-arg", "--glob", "--rg-arg", "**/Docs/*.md"]
        a = self.run_search(PY_BIN, self.py_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        b = self.run_search(RUST_BIN, self.rs_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        self.assertEqual([r["name"] for r in a["results"]], ["Cling Notes.md"])
        self.assertEqual([r["name"] for r in b["results"]], ["Cling Notes.md"])
        # --max-filesize 0 表示 0 字节上限，与 rg 一致
        extra = ["--rg-arg", "--max-filesize", "--rg-arg", "0"]
        a = self.run_search(PY_BIN, self.py_db, f"in:{self.docs} [alpha]", deep=True,
                            extra_args=extra)
        b = self.run_search(RUST_BIN, self.rs_db, f"in:{self.docs} [alpha]", deep=True,
                            extra_args=extra)
        self.assertEqual(a["count"], 0)
        self.assertEqual(b["count"], 0)
        # 多个 glob 最后一个匹配的规则生效（与 rg 一致）
        extra = ["--rg-arg", "--glob", "--rg-arg", "!*.md",
                 "--rg-arg", "--glob", "--rg-arg", "*.md"]
        a = self.run_search(PY_BIN, self.py_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        b = self.run_search(RUST_BIN, self.rs_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        self.assertEqual([r["name"] for r in a["results"]], ["Cling Notes.md"])
        self.assertEqual([r["name"] for r in b["results"]], ["Cling Notes.md"])
        # glob 中的单个 * 不跨越 '/'，** 可以跨越
        extra = ["--rg-arg", "--glob", "--rg-arg", "*/Docs/*.md"]
        a = self.run_search(PY_BIN, self.py_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        b = self.run_search(RUST_BIN, self.rs_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        self.assertEqual(a["count"], 0)
        self.assertEqual(b["count"], 0)
        extra = ["--rg-arg", "--glob", "--rg-arg", "**/Docs/*.md"]
        a = self.run_search(PY_BIN, self.py_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        b = self.run_search(RUST_BIN, self.rs_db, f"in:{self.docs} [beta]", deep=True,
                            extra_args=extra)
        self.assertEqual([r["name"] for r in a["results"]], ["Cling Notes.md"])
        self.assertEqual([r["name"] for r in b["results"]], ["Cling Notes.md"])

    def test_regex_lookaround_and_backref_parity(self):
        root = os.path.join(self.base, "Rx")
        os.makedirs(root, exist_ok=True)
        for name in ("abc-abc.txt", "abc-def.txt", "note2026.md"):
            with open(os.path.join(root, name), "w", encoding="utf-8") as fh:
                fh.write("x\n")
        r1 = subprocess.run(
            [sys.executable, PY_BIN, "index", "build", "--db", self.py_db, "--root", self.base],
            capture_output=True, text=True)
        self.assertEqual(r1.returncode, 0, r1.stderr)
        r2 = subprocess.run(
            [RUST_BIN, "index", "build", "--db", self.rs_db, "--root", self.base],
            capture_output=True, text=True)
        self.assertEqual(r2.returncode, 0, r2.stderr)
        for q in (
            r"regex:^([a-z]+)-\1\.txt$",
            r"regex:(?<=note)2026",
            r"regex:note(?!2025)",
            r"regex:(?=cve)",
            r"case:regex:(?=CVE)",
            r"case:regex:^([a-z]+)-\1\.txt$",
        ):
            with self.subTest(q=q):
                self.assert_same(q)

    def test_content_queries(self):
        queries = [
            f"in:{self.docs} [alpha beta]",
            f"in:{self.docs} [gamma|beta]",
            f"in:{self.downloads} [!alpha]",
            f"report in:{self.docs} [beta]",
            f"in:{self.docs} [alpha] [!old]",
            f'in:{self.docs} ["alpha beta"]',
            f"x in:{self.base} [alpha beta]",
            f"in:{self.docs} [预算]",
            f"content:alpha in:{self.downloads}",
        ]
        for q in queries:
            with self.subTest(q=q):
                self.assert_same(q, deep=True)

    def test_everything_syntax(self):
        day = datetime.datetime.fromtimestamp(OLD_TS).strftime("%Y-%m-%d")
        queries = [
            "CVE-2026 .pcap SEC/",
            f"CVE-2026 .pcap in:{self.sec}",
            "SEC/CVE-2026",
            "report|budget",
            "report | budget",
            "report <budget|draft>",
            "!draft .pdf",
            f"!<draft budget> in:{self.docs}",
            "*.pcap SEC/",
            "report*",
            "?lg*",
            "CVE-2026-????.pcap",
            "wfn:report_2026.pdf",
            "wfn:*.pcap",
            "path:*/SEC/*.pcap",
            f"file:*.pdf in:{self.docs}",
            "folder:Docs",
            "type:file .pcap",
            f"type:folder in:{self.docs}",
            f"size:>10b in:{self.docs}",
            f"size:<=6b .pdf in:{self.docs}",
            f"size:6b .pdf in:{self.docs}",
            f"size:5b..20b in:{self.docs}",
            f"dm:today .pcap in:{self.sec}",
            f"dm:{day} .pcap in:{self.sec}",
            f"dm:>{day} .pcap in:{self.sec}",
            f"dm:<{day} .pcap in:{self.sec}",
            "fuzzy:clg",
            '"final report"',
            "dc:today",
            "regex:foo",
            "regex:^cve-2026-\\d{4}\\.pcap$",
            "regex:SEC/CVE-2026-\\d+\\.pcap$",
            'regex:"^(cve-2026-1234|budget)"',
            "regex:(",
            "regex:(?=cve)",
            "case:Cling",
            "case:CLING",
            "nocase:Cling",
            "startwith:report",
            "endwith:.pcap",
            "case:startwith:CVE",
            "case:endwith:.PCAP",
            "empty:",
            "unique:name",
            "unique:",
            "attrib:d",
            "attrib:h",
            "attrib:!h",
            "attrib:r",
            "case:regex:^CVE",
            "case:regex:^cve",
            f"dc:{day} .pcap in:{self.sec}",
            f"dc:>{day} .pcap in:{self.sec}",
            f"da:{day} .pcap in:{self.sec}",
            f"da:>{day} .pcap in:{self.sec}",
            "da:today .pcap SEC/",
            "dc:nonsense",
            "dupe:",
            "dupe:name",
            "dupe:size",
            "sizedupe:",
            "dupe:size .pcap SEC/",
            "dupe:bogus",
            "dupe:size folder:",
            "unknown:foo",
            "<report|budget> .pdf",
            "*/SEC/*.pcap",
            '!"CVE-2026" .pcap SEC/',
            "SEC\\",
            '"*.pcap"',
        ]
        for q in queries:
            with self.subTest(q=q):
                self.assert_same(q)

    def test_missing_index(self):
        missing = os.path.join(self.base, "nope.bin")
        for binary, db in ((PY_BIN, os.path.join(self.base, "nope.sqlite")), (RUST_BIN, missing)):
            args = [binary, "search", "x", "--db", db, "--json"]
            if binary == PY_BIN:
                args = [sys.executable] + args
            proc = subprocess.run(args, capture_output=True, text=True)
            self.assertEqual(proc.returncode, 2)
            self.assertIn("clingx index build", proc.stderr)

    def test_index_stats(self):
        proc = subprocess.run([RUST_BIN, "index", "stats", "--db", self.rs_db],
                              capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("文件：14", proc.stdout)
        self.assertIn("文件夹：5", proc.stdout)
        self.assertIn(self.base, proc.stdout)

    def test_stats_json(self):
        for binary, db in ((PY_BIN, self.py_db), (RUST_BIN, self.rs_db)):
            args = [binary, "index", "stats", "--db", db, "--json"]
            if binary == PY_BIN:
                args = [sys.executable] + args
            proc = subprocess.run(args, capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            data = json.loads(proc.stdout)
            self.assertTrue(data["exists"])
            self.assertEqual(data["files"], 14)
            self.assertEqual(data["dirs"], 5)
            self.assertGreater(data["sizeBytes"], 0)
            self.assertIsInstance(data["builtAt"], (int, float))
            self.assertGreater(data["builtAt"], 0)
            self.assertRegex(data["builtAtIso"], r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")
            self.assertIn(self.base, data["roots"])

    def test_missing_stats_json(self):
        for binary, db in ((PY_BIN, os.path.join(self.base, "nope.sqlite")),
                           (RUST_BIN, os.path.join(self.base, "nope.bin"))):
            args = [binary, "index", "stats", "--db", db, "--json"]
            if binary == PY_BIN:
                args = [sys.executable] + args
            proc = subprocess.run(args, capture_output=True, text=True)
            self.assertEqual(proc.returncode, 1)
            data = json.loads(proc.stdout)
            self.assertFalse(data["exists"])

    def test_index_permissions_verify_and_recovery(self):
        for path in (self.py_db, self.rs_db):
            self.assertEqual(stat.S_IMODE(os.stat(path).st_mode), 0o600)
        for binary, db in ((PY_BIN, self.py_db), (RUST_BIN, self.rs_db)):
            args = [binary, "index", "verify", "--db", db, "--json"]
            if binary == PY_BIN:
                args = [sys.executable] + args
            proc = subprocess.run(args, capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            data = json.loads(proc.stdout)
            self.assertTrue(data["ok"])
            self.assertIn("checksum", data)
            self.assertEqual(data["files"], 14)

        # 默认应用数据目录：父目录 0700、索引文件 0600（Python 与 Rust 均如此）。
        private_root = os.path.join(self.base, "private-root")
        os.makedirs(private_root)
        with open(os.path.join(private_root, "x.txt"), "w", encoding="utf-8") as fh:
            fh.write("x\n")
        for binary, name in ((PY_BIN, "py"), (RUST_BIN, "rs")):
            data_dir = os.path.join(self.base, f"home-{name}", "Library",
                                    "Application Support", "clingx")
            os.makedirs(data_dir)
            os.chmod(data_dir, 0o755)
            db = os.path.join(data_dir, "index.sqlite" if binary == PY_BIN else "index.bin")
            args = [binary, "index", "build", "--db", db, "--root", private_root]
            if binary == PY_BIN:
                args = [sys.executable] + args
            proc = subprocess.run(args, capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(stat.S_IMODE(os.stat(db).st_mode), 0o600, f"{name} file")
            self.assertEqual(stat.S_IMODE(os.stat(data_dir).st_mode), 0o700, f"{name} dir")

        # Rust 校验和能发现载荷位翻转；Python 能发现损坏的数据库文件。
        rust_copy = os.path.join(self.base, "rust-corrupt.bin")
        with open(self.rs_db, "rb") as fh:
            raw = bytearray(fh.read())
        size_off = int.from_bytes(raw[96:104], "little")
        raw[size_off] ^= 0x01
        with open(rust_copy, "wb") as fh:
            fh.write(raw)
        proc = subprocess.run([RUST_BIN, "index", "verify", "--db", rust_copy, "--json"],
                              capture_output=True, text=True)
        self.assertEqual(proc.returncode, 1)
        self.assertFalse(json.loads(proc.stdout)["ok"])

        py_copy = os.path.join(self.base, "py-corrupt.sqlite")
        with open(py_copy, "wb") as fh:
            fh.write(b"not a sqlite database")
        proc = subprocess.run([sys.executable, PY_BIN, "index", "verify", "--db", py_copy, "--json"],
                              capture_output=True, text=True)
        self.assertEqual(proc.returncode, 1)
        self.assertFalse(json.loads(proc.stdout)["ok"])

    def test_home_ranking(self):
        # A way 按路径排在 Home 前；把 HOME 指向 Home 后，个人目录里的同名文件应当排第一
        env = dict(os.environ, HOME=self.home)
        a = self.run_search(PY_BIN, self.py_db, "readme", env=env)
        b = self.run_search(RUST_BIN, self.rs_db, "readme", env=env)
        self.assertEqual([r["path"] for r in a["results"]],
                         [r["path"] for r in b["results"]])
        self.assertTrue(a["results"][0]["path"].startswith(self.home + os.sep),
                        a["results"])
        other = dict(os.environ, HOME="/nonexistent-home-clingx")
        c = self.run_search(RUST_BIN, self.rs_db, "readme", env=other)
        d = self.run_search(PY_BIN, self.py_db, "readme", env=other)
        self.assertEqual([r["path"] for r in c["results"]],
                         [r["path"] for r in d["results"]])
        self.assertFalse(c["results"][0]["path"].startswith(self.home + os.sep),
                         c["results"])


class RustServerTests(ParityBase):
    def setUp(self):
        super().setUp()
        self.proc = subprocess.Popen(
            [RUST_BIN, "serve", "--host", "127.0.0.1", "--port", "0",
             "--token", "secret", "--db", self.rs_db],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        line = self.proc.stdout.readline()
        m = re.search(r"监听 127\.0\.0\.1:(\d+)", line)
        self.assertIsNotNone(m, f"服务器未就绪：{line!r}")
        self.port = int(m.group(1))
        self.base_url = f"http://127.0.0.1:{self.port}"

    def tearDown(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        if self.proc.stdout:
            self.proc.stdout.close()
        super().tearDown()

    def get(self, path, headers=None):
        req = urllib.request.Request(self.base_url + path, headers=headers or {})
        try:
            with urllib.request.urlopen(req, timeout=10) as resp:
                return resp.status, resp.read(), dict(resp.headers)
        except urllib.error.HTTPError as exc:
            body = exc.read()
            exc.close()
            return exc.code, body, dict(exc.headers)

    def post(self, path, body: bytes, headers=None):
        req = urllib.request.Request(self.base_url + path, data=body,
                                     headers=headers or {}, method="POST")
        try:
            with urllib.request.urlopen(req, timeout=10) as resp:
                return resp.status, resp.read(), dict(resp.headers)
        except urllib.error.HTTPError as exc:
            data = exc.read()
            exc.close()
            return exc.code, data, dict(exc.headers)

    def test_healthz(self):
        status, body, _ = self.get("/healthz")
        self.assertEqual(status, 200)
        data = json.loads(body)
        self.assertTrue(data["ok"])
        self.assertEqual(data["name"], "clingx")

    def test_token_required(self):
        status, body, headers = self.get("/")
        self.assertEqual(status, 200)
        self.assertIn(b"clingx", body)
        self.assertNotIn(b"secret", body)
        self.assertNotIn("Set-Cookie", headers)
        status, _, _ = self.get("/api/search?q=clg")
        self.assertEqual(status, 403)
        status, _, _ = self.get("/api/search?q=clg&token=wrong")
        self.assertEqual(status, 403)
        status, _, _ = self.post("/api/auth", b"", {"X-Token": "wrong"})
        self.assertEqual(status, 403)
        status, _, headers = self.post("/api/auth", b"", {"X-Token": "secret"})
        self.assertEqual(status, 200)
        self.assertIn("Set-Cookie", headers)
        # 旧链接里的 ?token= 不再被接受
        status, _, headers = self.get("/?token=secret")
        self.assertEqual(status, 200)
        self.assertNotIn("Set-Cookie", headers)
        status, _, _ = self.get("/api/search?q=clg&token=secret")
        self.assertEqual(status, 403)

    def test_search_endpoint(self):
        status, body, _ = self.get("/api/search?q=clg", headers={"X-Token": "secret"})
        self.assertEqual(status, 200)
        data = json.loads(body)
        self.assertEqual(data["count"], 1)
        self.assertEqual([r["name"] for r in data["results"]], ["clg-setup.dmg"])
        status, body, _ = self.get("/api/search?q=.pdf%20!draft", headers={"X-Token": "secret"})
        data = json.loads(body)
        self.assertEqual([r["name"] for r in data["results"]], ["report_2026.pdf"])
        status, body, _ = self.get("/api/search?q=", headers={"X-Token": "secret"})
        self.assertEqual(json.loads(body)["count"], 0)

    def test_header_and_cookie_auth(self):
        status, _, _ = self.get("/api/search?q=clg", headers={"X-Token": "secret"})
        self.assertEqual(status, 200)
        status, _, _ = self.get("/api/search?q=clg", headers={"Cookie": "clingx_token=secret"})
        self.assertEqual(status, 200)

    def test_download(self):
        target = os.path.join(self.docs, "clinging-guide.txt")
        url = "/download?path=" + urllib.parse.quote(target)
        status, body, headers = self.get(url, headers={"X-Token": "secret"})
        self.assertEqual(status, 200)
        self.assertEqual(body, b"alpha beta gamma\n")
        self.assertIn("attachment", headers.get("Content-Disposition", ""))
        status, _, _ = self.get(url)
        self.assertEqual(status, 403)
        status, _, _ = self.get(
            "/download?path=" + urllib.parse.quote("/nonexistent/xyz"), headers={"X-Token": "secret"})
        self.assertEqual(status, 404)
        # 索引之外的文件（哪怕存在且可读）也不能下载
        status, _, _ = self.get(
            "/download?path=" + urllib.parse.quote(self.rs_db), headers={"X-Token": "secret"})
        self.assertEqual(status, 403)

    def test_download_rejects_symlink_replacement(self):
        import urllib.parse

        target = os.path.join(self.docs, "clinging-guide.txt")
        with open(target, "rb") as fh:
            orig = fh.read()
        try:
            os.remove(target)
            os.symlink(self.rs_db, target)
            url = "/download?path=" + urllib.parse.quote(target)
            status, _, _ = self.get(url, headers={"X-Token": "secret"})
            self.assertEqual(status, 403)
            body = json.dumps({"paths": [target]}).encode()
            status, _, _ = self.post(
                "/api/zip", body, {"Content-Type": "application/json", "X-Token": "secret"})
            self.assertEqual(status, 403)
        finally:
            if os.path.lexists(target):
                os.remove(target)
            with open(target, "wb") as fh:
                fh.write(orig)

    def test_download_rejects_symlink_parent_replacement(self):
        import urllib.parse

        with tempfile.TemporaryDirectory() as secret_dir:
            with open(os.path.join(secret_dir, "target.txt"), "w", encoding="utf-8") as fh:
                fh.write("secret\n")
            live = os.path.join(self.docs, "live")
            os.makedirs(live)
            victim = os.path.join(live, "target.txt")
            with open(victim, "w", encoding="utf-8") as fh:
                fh.write("ok\n")
            subprocess.run(
                [RUST_BIN, "index", "build", "--db", self.rs_db, "--root", self.base],
                capture_output=True, text=True, check=True)
            os.remove(victim)
            os.rmdir(live)
            os.symlink(secret_dir, live)
            url = "/download?path=" + urllib.parse.quote(victim)
            status, _, _ = self.get(url, headers={"X-Token": "secret"})
            self.assertEqual(status, 403)

    def test_zip(self):
        chinese = os.path.join(self.docs, "中文 笔记.txt")
        paths = [os.path.join(self.docs, "clinging-guide.txt"), chinese]
        body = json.dumps({"paths": paths}).encode()
        status, data, headers = self.post(
            "/api/zip", body, {"Content-Type": "application/json", "X-Token": "secret"})
        self.assertEqual(status, 200, data[:200])
        self.assertEqual(headers.get("Content-Type"), "application/zip")
        with zipfile.ZipFile(io.BytesIO(data)) as zf:
            names = set(zf.namelist())
            self.assertEqual(names, {"clinging-guide.txt", "中文 笔记.txt"})
            self.assertEqual(zf.read("clinging-guide.txt"), b"alpha beta gamma\n")
            self.assertEqual(zf.read("中文 笔记.txt").decode("utf-8"), "alpha 中文\n")
            self.assertTrue(all(i.compress_type == zipfile.ZIP_DEFLATED for i in zf.infolist()))
        status, _, _ = self.post("/api/zip", body, {"Content-Type": "application/json"})
        self.assertEqual(status, 403)

    def test_zip_collision_and_bad_requests(self):
        other = os.path.join(self.downloads, "clinging-guide.txt")
        with open(other, "w", encoding="utf-8") as fh:
            fh.write("other\n")
        r = subprocess.run(
            [RUST_BIN, "index", "build", "--db", self.rs_db, "--root", self.base],
            capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        paths = [os.path.join(self.docs, "clinging-guide.txt"), other]
        status, data, _ = self.post("/api/zip", json.dumps({"paths": paths}).encode(),
                                    {"X-Token": "secret"})
        self.assertEqual(status, 200)
        with zipfile.ZipFile(io.BytesIO(data)) as zf:
            self.assertEqual(len(zf.namelist()), 2)
        status, _, _ = self.post("/api/zip", b"not json", {"X-Token": "secret"})
        self.assertEqual(status, 400)
        status, _, _ = self.post("/api/zip", b'{"paths": "x"}', {"X-Token": "secret"})
        self.assertEqual(status, 400)
        status, _, _ = self.get("/nope")
        self.assertEqual(status, 404)

    def test_server_rejects_non_loopback(self):
        proc = subprocess.run(
            [RUST_BIN, "serve", "--host", "0.0.0.0", "--port", "0",
             "--token", "secret", "--db", self.rs_db],
            capture_output=True, text=True, timeout=10,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("回环", proc.stderr)

    def test_server_missing_index(self):
        missing = os.path.join(self.base, "none.bin")
        proc = subprocess.Popen(
            [RUST_BIN, "serve", "--host", "127.0.0.1", "--port", "0",
             "--token", "t", "--db", missing],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        try:
            line = proc.stdout.readline()
            port = int(re.search(r":(\d+)", line).group(1))
            req = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/search?q=x", headers={"X-Token": "t"})
            with self.assertRaises(urllib.error.HTTPError) as ctx:
                urllib.request.urlopen(req, timeout=10)
            body = ctx.exception.read()
            ctx.exception.close()
            self.assertEqual(ctx.exception.code, 500)
            self.assertIn("索引不存在", json.loads(body)["error"])
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
            if proc.stdout:
                proc.stdout.close()


class EngineTests(ParityBase):
    def start_engine(self, db, env=None):
        e = dict(os.environ)
        if env:
            e.update(env)
        proc = subprocess.Popen(
            [RUST_BIN, "engine", "--db", db],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", bufsize=1, env=e,
        )
        return proc

    def send(self, proc, req):
        proc.stdin.write(json.dumps(req, ensure_ascii=False) + "\n")
        proc.stdin.flush()
        line = proc.stdout.readline()
        self.assertTrue(line, "engine 未返回响应")
        return json.loads(line)

    def stop_engine(self, proc):
        try:
            if proc.poll() is None:
                proc.stdin.write(json.dumps({"cmd": "shutdown"}) + "\n")
                proc.stdin.flush()
                proc.stdout.readline()
                proc.wait(timeout=5)
        except Exception:
            proc.kill()
            proc.wait(timeout=5)
        finally:
            for fh in (proc.stdin, proc.stdout, proc.stderr):
                try:
                    fh.close()
                except Exception:
                    pass

    def test_engine_parity_and_dupe_cache(self):
        proc = self.start_engine(self.rs_db)
        try:
            queries = [
                "clg", "report .pdf !draft", f"in:{self.docs}", "中文",
                '"final report"', "ext:txt;md", "dc:today", "regex:\\.rs$",
                "dupe:", "dupe:size", "dupe:name", "zzzznotfound",
            ]
            for q in queries:
                with self.subTest(q=q):
                    cli = self.run_search(RUST_BIN, self.rs_db, q, limit=100)
                    first = self.send(proc, {"cmd": "search", "query": q, "limit": 100})
                    second = self.send(proc, {"cmd": "search", "query": q, "limit": 100})
                    for eng in (first, second):
                        self.assertNotIn("ok", eng)
                        self.assertEqual(eng["query"], cli["query"])
                        self.assertEqual(eng["count"], cli["count"])
                        self.assertEqual(eng["total"], cli["total"])
                        self.assertEqual(eng["results"], cli["results"])
                        self.assertEqual(eng.get("warnings", []), cli.get("warnings", []))
                        self.assertIsInstance(eng["elapsedMs"], (int, float))
                    # 对照 Python 参考实现
                    py = self.run_search(PY_BIN, self.py_db, q, limit=100)
                    self.assertEqual([r["path"] for r in first["results"]],
                                     [r["path"] for r in py["results"]])
            # 全量模式：count == total，结果与 CLI --all、Python --all 一致
            cli_all = self.run_search(RUST_BIN, self.rs_db, "", all_results=True)
            eng_all = self.send(proc, {"cmd": "search", "query": "", "all": True})
            py_all = self.run_search(PY_BIN, self.py_db, "", all_results=True)
            self.assertEqual(eng_all["count"], eng_all["total"])
            self.assertEqual(eng_all["count"], cli_all["total"])
            self.assertEqual(eng_all["results"], cli_all["results"])
            self.assertEqual([r["path"] for r in eng_all["results"]],
                             [r["path"] for r in py_all["results"]])
            capped = self.send(proc, {"cmd": "search", "query": "", "limit": 2})
            self.assertEqual(capped["count"], 2)
            self.assertEqual(capped["total"], eng_all["total"])
            page = self.send(proc, {"cmd": "search", "query": "", "limit": 2, "offset": 1})
            self.assertEqual([r["path"] for r in page["results"]],
                             [r["path"] for r in eng_all["results"][1:3]])
            self.assertEqual(page["total"], eng_all["total"])
            all_page = self.send(proc, {"cmd": "search", "query": "", "all": True, "offset": 2})
            self.assertEqual(all_page["count"], eng_all["count"] - 2)
            self.assertEqual(all_page["total"], eng_all["total"])
            self.assertEqual([r["path"] for r in all_page["results"]],
                             [r["path"] for r in eng_all["results"][2:]])
            # 空查询首屏：最近修改的文件，按 mtime 降序，total 等于返回条数
            recent = self.send(proc, {"cmd": "recent", "limit": 5})
            self.assertEqual(recent["query"], "")
            self.assertEqual(recent["count"], len(recent["results"]))
            self.assertEqual(recent["total"], recent["count"])
            self.assertLessEqual(recent["count"], 5)
            self.assertTrue(all(not r["is_dir"] for r in recent["results"]))
            mtimes = [r["mtime"] for r in recent["results"]]
            self.assertEqual(mtimes, sorted(mtimes, reverse=True))
            # all 字段类型错误应报错而不是崩溃
            bad_all = self.send(proc, {"cmd": "search", "query": "clg", "all": "yes"})
            self.assertFalse(bad_all["ok"])
            # stats 与 CLI --json 完全一致
            cli_stats = subprocess.run(
                [RUST_BIN, "index", "stats", "--json", "--db", self.rs_db],
                capture_output=True, text=True)
            self.assertEqual(cli_stats.returncode, 0, cli_stats.stderr)
            eng_stats = self.send(proc, {"cmd": "stats"})
            self.assertEqual(eng_stats, json.loads(cli_stats.stdout))
            self.assertTrue(eng_stats["exists"])
        finally:
            self.stop_engine(proc)

    def test_engine_protocol_errors_and_missing_index(self):
        proc = self.start_engine(self.rs_db)
        try:
            self.assertEqual(self.send(proc, {"cmd": "ping"}), {"ok": True})
            self.assertEqual(self.send(proc, {"cmd": "nope"}).get("ok"), False)
            proc.stdin.write("not json\n")
            proc.stdin.flush()
            bad = json.loads(proc.stdout.readline())
            self.assertFalse(bad["ok"])
            self.assertEqual(bad["code"], 1)
            # 坏请求之后引擎仍可用
            ok = self.send(proc, {"cmd": "search", "query": "clg", "limit": 5})
            self.assertEqual(ok["count"], 1)
            bad_type = self.send(proc, {"cmd": "search", "query": 123})
            self.assertFalse(bad_type["ok"])
            # 末尾多余内容、未关闭字符串、非法 UTF-8 都不能杀死引擎
            proc.stdin.write('{"cmd":"ping"} junk\n')
            proc.stdin.flush()
            self.assertFalse(json.loads(proc.stdout.readline())["ok"])
            proc.stdin.buffer.write(b"\xff\xfe\n")
            proc.stdin.buffer.flush()
            self.assertFalse(json.loads(proc.stdout.readline())["ok"])
            self.assertEqual(self.send(proc, {"cmd": "ping"}), {"ok": True})
        finally:
            self.stop_engine(proc)

        missing = os.path.join(self.base, "none.bin")
        proc = self.start_engine(missing)
        try:
            res = self.send(proc, {"cmd": "search", "query": "clg"})
            self.assertFalse(res["ok"])
            self.assertEqual(res["code"], 2)
            self.assertIn("索引不存在", res["error"])
            st = self.send(proc, {"cmd": "stats"})
            self.assertFalse(st["exists"])
            self.assertEqual(st["db"], missing)
        finally:
            self.stop_engine(proc)

    def test_engine_detects_index_rebuild_and_removal(self):
        extra = os.path.join(self.base, "Extra")
        os.makedirs(extra, exist_ok=True)
        a = os.path.join(self.docs, "pair.bin")
        b = os.path.join(self.downloads, "pair.bin")
        c = os.path.join(extra, "pair.bin")
        for path in (a, b):
            with open(path, "wb") as fh:
                fh.write(b"same-content\n")
            os.utime(path, (OLD_TS, OLD_TS))
        db = os.path.join(self.dbtmp.name, "eng.bin")
        r = subprocess.run(
            [RUST_BIN, "index", "build", "--db", db, "--root", self.base],
            capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        proc = self.start_engine(db)
        try:
            res1 = self.send(proc, {"cmd": "search", "query": "dupe:", "limit": 50})
            paths1 = {x["path"] for x in res1["results"]}
            self.assertIn(a, paths1)
            self.assertIn(b, paths1)
            self.assertNotIn(c, paths1)
            # 索引文件更新（新文件 + 重建）：引擎必须检测 stamp 变化、重开并清空去重缓存
            with open(c, "wb") as fh:
                fh.write(b"same-content\n")
            os.utime(c, (OLD_TS, OLD_TS))
            r = subprocess.run(
                [RUST_BIN, "index", "build", "--db", db, "--root", self.base],
                capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            res2 = self.send(proc, {"cmd": "search", "query": "dupe:", "limit": 50})
            paths2 = {x["path"] for x in res2["results"]}
            self.assertIn(c, paths2)
            self.assertEqual(self.send(proc, {"cmd": "search", "query": "pair.bin"})["count"], 3)
            self.assertTrue(self.send(proc, {"cmd": "stats"})["exists"])
            # 索引被删除：返回 code 2，且之后重建仍能恢复
            os.remove(db)
            gone = self.send(proc, {"cmd": "search", "query": "pair.bin"})
            self.assertFalse(gone["ok"])
            self.assertEqual(gone["code"], 2)
            self.assertIn("索引不存在", gone["error"])
            self.assertFalse(self.send(proc, {"cmd": "stats"})["exists"])
            r = subprocess.run(
                [RUST_BIN, "index", "build", "--db", db, "--root", self.base],
                capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            back = self.send(proc, {"cmd": "search", "query": "pair.bin"})
            self.assertEqual(back["count"], 3)
        finally:
            self.stop_engine(proc)

    def test_engine_idle_exit(self):
        proc = self.start_engine(self.rs_db, env={"CLINGX_ENGINE_IDLE_SECS": "1"})
        try:
            self.assertEqual(self.send(proc, {"cmd": "ping"}), {"ok": True})
            # 不关闭 stdin；空闲看门狗应让引擎在约 1 秒后自行退出（释放 mmap/缓存）。
            rc = proc.wait(timeout=6)
            self.assertEqual(rc, 0)
        finally:
            try:
                proc.stdin.close()
            except Exception:
                pass
            for fh in (proc.stdout, proc.stderr):
                try:
                    fh.close()
                except Exception:
                    pass


if __name__ == "__main__":
    unittest.main()
