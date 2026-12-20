import datetime
import io
import json
import os
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
import zipfile
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
if ROOT not in sys.path:
    sys.path.insert(0, ROOT)

OLD_TS = 1768478400.0  # 2026-01-15 12:00 UTC

from clingx import content, index, server  # noqa: E402
from clingx.query import (  # noqa: E402
    And,
    Content,
    DateAccessed,
    DateCreated,
    DirsOnly,
    Dupe,
    Ext,
    FilesOnly,
    InDirs,
    NameContains,
    Not,
    RegexPattern,
    expand_dir,
    fuzzy_subsequence,
    glob_fuzzy,
    glob_match,
    parse_query,
)
from clingx.search import IndexMissing, search  # noqa: E402


def _leaves(node, out):
    if isinstance(node, (And,)):
        for c in node.children:
            _leaves(c, out)
    elif hasattr(node, "children"):
        for c in node.children:
            _leaves(c, out)
    elif hasattr(node, "child"):
        out.append(node)
        _leaves(node.child, out)
    else:
        out.append(node)


class QueryTests(unittest.TestCase):
    def test_basic_tokens(self):
        q = parse_query('report .pdf ext:docx,md !draft in:downloads')
        leaves = []
        _leaves(q.ast, leaves)
        self.assertIn(NameContains("report"), leaves)
        self.assertIn(NameContains(".pdf"), leaves)
        self.assertIn(Ext(("docx", "md")), leaves)
        self.assertIn(Not(NameContains("draft")), leaves)
        self.assertIn(InDirs((expand_dir("downloads"),)), leaves)

    def test_brackets(self):
        q = parse_query('x [预算 2026 | "final report"] [!old]')
        self.assertEqual(len(q.content_groups), 2)
        self.assertEqual(q.content_groups[0].alternatives, [["预算", "2026"], ["final report"]])
        self.assertEqual(q.content_groups[1].alternatives, [["old"]])
        leaves = []
        _leaves(q.ast, leaves)
        self.assertIn(NameContains("x"), leaves)
        self.assertIn(Content(0), leaves)
        self.assertIn(Not(Content(1)), leaves)

    def test_folder_file_literal(self):
        q = parse_query('folder:proj file:readme \'Exact "quoted"')
        leaves = []
        _leaves(q.ast, leaves)
        self.assertTrue(any(isinstance(x, DirsOnly) for x in leaves))
        self.assertTrue(any(isinstance(x, FilesOnly) for x in leaves))
        self.assertIn(NameContains("proj"), leaves)
        self.assertIn(NameContains("readme"), leaves)
        self.assertIn(NameContains("exact"), leaves)
        self.assertIn(NameContains("quoted"), leaves)

    def test_content_colon(self):
        q = parse_query('content:alpha in:"/tmp/x"')
        self.assertTrue(q.has_content)
        self.assertEqual(q.content_groups[0].alternatives, [["alpha"]])
        self.assertEqual(q.conjunctive_in_dirs(), ["/tmp/x"])

    def test_glob_fuzzy_escapes(self):
        self.assertEqual(glob_fuzzy("abc"), "*a*b*c*")
        self.assertEqual(glob_fuzzy("a[b"), "*a*[[]*b*")
        self.assertTrue(fuzzy_subsequence("clg", "cling"))
        self.assertFalse(fuzzy_subsequence("glc", "cling"))
        self.assertTrue(glob_match("*.pdf", "report.pdf"))
        self.assertTrue(glob_match("report*", "report_2026.pdf"))
        self.assertFalse(glob_match("report*", "draft-report.pdf"))
        self.assertTrue(glob_match("cve-2026-????.pcap", "cve-2026-1234.pcap"))
        self.assertFalse(glob_match("cve-2026-?.pcap", "cve-2026-1234.pcap"))

    def test_regex_and_dupe_parse(self):
        q = parse_query(r'regex:^CVE-\d+ regex:/SEC/.* dupe: dupe:name dupe:size dupe:bogus regex:(')
        leaves = []
        _leaves(q.ast, leaves)
        rx = [x for x in leaves if isinstance(x, RegexPattern)]
        self.assertEqual(len(rx), 2)
        self.assertFalse(rx[0].on_path)
        self.assertTrue(rx[1].on_path)
        dupes = {x.mode for x in leaves if isinstance(x, Dupe)}
        self.assertEqual(dupes, {"default", "name", "size"})
        self.assertTrue(any("无法解析 regex: (" in w for w in q.warnings))
        self.assertTrue(any("不支持的 dupe: 参数 bogus" in w for w in q.warnings))

    def test_new_everything_functions_parse(self):
        from clingx.query import (
            Attrib,
            CaseSensitive,
            Empty,
            NameEndsWith,
            NameStartsWith,
            Unique,
        )

        q = parse_query("case:foo")
        leaves = []
        _leaves(q.ast, leaves)
        self.assertIn(CaseSensitive(child=NameContains("foo")), leaves)

        q = parse_query("startwith:pre endwith:.md empty: unique:name attrib:h")
        leaves = []
        _leaves(q.ast, leaves)
        self.assertIn(NameStartsWith(text="pre"), leaves)
        self.assertIn(NameEndsWith(text=".md"), leaves)
        self.assertIn(Empty(), leaves)
        self.assertIn(Unique(mode="name"), leaves)
        self.assertIn(Attrib(require_dir=None, require_hidden=True), leaves)

        q = parse_query("case:startwith:Start")
        leaves = []
        _leaves(q.ast, leaves)
        self.assertIn(CaseSensitive(child=NameStartsWith(text="Start")), leaves)

        q = parse_query("nocase:FOO startwith:ba")
        leaves = []
        _leaves(q.ast, leaves)
        self.assertNotIn(CaseSensitive(child=NameContains("foo")), leaves)
        self.assertIn(NameStartsWith(text="ba"), leaves)

        q = parse_query("attrib:r unique:bogus")
        self.assertTrue(any("不支持的 attrib: r" in w for w in q.warnings))
        self.assertTrue(any("不支持的 unique: 参数 bogus" in w for w in q.warnings))

    def test_date_functions_parse(self):
        q = parse_query("dc:today da:>=2026-01-01")
        leaves = []
        _leaves(q.ast, leaves)
        self.assertTrue(any(isinstance(x, DateCreated) for x in leaves))
        self.assertTrue(any(isinstance(x, DateAccessed) for x in leaves))
        q2 = parse_query("dc:nonsense")
        self.assertTrue(any("无法解析日期函数 dc: nonsense" in w for w in q2.warnings))

    def test_boolean_and_wildcard_parse(self):
        from clingx.query import NameGlob
        q = parse_query('a b|c')
        self.assertIsInstance(q.ast, __import__("clingx.query", fromlist=["Or"]).Or)
        q2 = parse_query('!<d e> "f g" *.pdf')
        leaves = []
        _leaves(q2.ast, leaves)
        self.assertIn(Not(__import__("clingx.query", fromlist=["And"]).And((
            NameContains("d"), NameContains("e")))), leaves)
        self.assertIn(NameContains("f g"), leaves)
        self.assertIn(NameGlob("*.pdf"), leaves)


class FixtureBase(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base = os.path.realpath(self.tmp.name)
        self.docs = os.path.join(self.base, "Docs")
        self.downloads = os.path.join(self.base, "Downloads")
        self.sec = os.path.join(self.base, "SEC")
        os.makedirs(self.docs)
        os.makedirs(self.downloads)
        os.makedirs(self.sec)
        files = {
            os.path.join(self.docs, "clinging-guide.txt"): "alpha beta gamma\n",
            os.path.join(self.docs, "Cling Notes.md"): "beta only\n",
            os.path.join(self.docs, "report_2026.pdf"): "alpha\n",
            os.path.join(self.docs, "draft-report.pdf"): "gamma\n",
            os.path.join(self.docs, "budget.xlsx"): "alpha 预算 2026\n",
            os.path.join(self.docs, "final report.txt"): "alpha beta\n",
            os.path.join(self.downloads, "clg-setup.dmg"): "binary-ish\n",
            os.path.join(self.downloads, "old_alpha.txt"): "alpha old\n",
            os.path.join(self.sec, "CVE-2026-1234.pcap"): "pcap one\n",
            os.path.join(self.sec, "CVE-2026-5678.pcap"): "pcap two\n",
            os.path.join(self.sec, "notes.txt"): "noise\n",
        }
        for path, text in files.items():
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(text)
        os.utime(os.path.join(self.sec, "CVE-2026-1234.pcap"), (OLD_TS, OLD_TS))
        self.db = os.path.join(self.base, "index.sqlite")
        index.build_index(self.db, roots=[self.base])
        self.by_name = files

    def tearDown(self):
        self.tmp.cleanup()

    def names(self, result):
        return [r["name"] for r in result["results"]]


class IndexSearchTests(FixtureBase):
    @unittest.skipIf(hasattr(os, "geteuid") and os.geteuid() == 0, "root 忽略目录权限")
    def test_rebuild_preserves_unreadable_subtree(self):
        secret = os.path.join(self.base, "Secret")
        os.makedirs(secret)
        with open(os.path.join(secret, "inside.txt"), "w", encoding="utf-8") as fh:
            fh.write("hidden\n")
        index.build_index(self.db, roots=[self.base])
        self.assertEqual(self.names(search("inside", db=self.db)), ["inside.txt"])
        with open(os.path.join(self.base, "visible2.txt"), "w", encoding="utf-8") as fh:
            fh.write("visible\n")
        os.chmod(secret, 0)
        try:
            index.build_index(self.db, roots=[self.base])
            self.assertIn("inside.txt", self.names(search("inside", db=self.db)))
            self.assertEqual(self.names(search("visible2", db=self.db)), ["visible2.txt"])
        finally:
            os.chmod(secret, 0o700)

    def test_index_counts(self):
        info = index.stats(self.db)
        self.assertTrue(info["exists"])
        self.assertEqual(info["files"], 11)

    def test_substring_and_fuzzy_extension(self):
        res = search("clg", db=self.db)
        self.assertEqual(self.names(res), ["clg-setup.dmg"])
        res = search("clinging", db=self.db)
        self.assertEqual(self.names(res), ["clinging-guide.txt"])
        res = search("fuzzy:clg", db=self.db)
        names = self.names(res)
        self.assertIn("clinging-guide.txt", names)
        self.assertIn("clg-setup.dmg", names)
        self.assertIn("Cling Notes.md", names)

    def test_everything_syntax(self):
        res = search("CVE-2026 .pcap SEC/", db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap"})
        res = search("report|budget", db=self.db)
        self.assertEqual(set(self.names(res)),
                         {"report_2026.pdf", "draft-report.pdf", "final report.txt", "budget.xlsx"})
        res = search("report <budget|draft>", db=self.db)
        self.assertEqual(self.names(res), ["draft-report.pdf"])
        res = search("*.pcap", db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap"})
        res = search("wfn:report_2026.pdf", db=self.db)
        self.assertEqual(self.names(res), ["report_2026.pdf"])
        res = search("path:*/SEC/*.pcap", db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap"})
        res = search("ext:pcap SEC/ size:>0", db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap"})
        res = search("!CVE-2026 .pcap in:" + self.sec, db=self.db)
        self.assertEqual(self.names(res), [])

    def test_everything_dates_and_warnings(self):
        day = datetime.datetime.fromtimestamp(OLD_TS).strftime("%Y-%m-%d")
        res = search(f"dm:{day} .pcap in:{self.sec}", db=self.db)
        self.assertEqual(self.names(res), ["CVE-2026-1234.pcap"])
        res = search(f"dm:>{day} .pcap in:{self.sec}", db=self.db)
        self.assertEqual(self.names(res), ["CVE-2026-5678.pcap"])
        res = search(f"dc:{day} .pcap in:{self.sec}", db=self.db)
        self.assertEqual(self.names(res), ["CVE-2026-1234.pcap"])
        res = search(f"dc:>{day} .pcap in:{self.sec}", db=self.db)
        self.assertEqual(self.names(res), ["CVE-2026-5678.pcap"])
        res = search(f"da:{day} .pcap in:{self.sec}", db=self.db)
        self.assertEqual(self.names(res), ["CVE-2026-1234.pcap"])
        res = search(f"da:>{day} .pcap in:{self.sec}", db=self.db)
        self.assertEqual(self.names(res), ["CVE-2026-5678.pcap"])

    def test_regex_search(self):
        res = search(r"regex:^cve-2026-\d{4}\.pcap$", db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap"})
        res = search(r"regex:SEC/CVE-2026-\d+\.pcap$", db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap"})
        res = search('regex:"^(cve-2026-1234|budget)"', db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "budget.xlsx"})
        res = search("regex:(", db=self.db)
        self.assertEqual(res["count"], 0)
        self.assertTrue(any("无法解析 regex: (" in w for w in res.get("warnings", [])))
        res = search("regex:(?=cve)", db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap"})
        self.assertNotIn("warnings", res)

    def test_regex_lookaround_and_backref(self):
        root = os.path.join(self.base, "Rx")
        os.makedirs(root)
        for name in ("abc-abc.txt", "abc-def.txt", "note2026.md"):
            with open(os.path.join(root, name), "w", encoding="utf-8") as fh:
                fh.write("x\n")
        db = os.path.join(self.base, "rx.sqlite")
        index.build_index(db, roots=[root])
        res = search(r"regex:^([a-z]+)-\1\.txt$", db=db)
        self.assertEqual(self.names(res), ["abc-abc.txt"])
        res = search(r"regex:(?<=note)2026", db=db)
        self.assertEqual(self.names(res), ["note2026.md"])
        res = search(r"regex:note(?!2025)", db=db)
        self.assertEqual(self.names(res), ["note2026.md"])

    def test_dupe_search(self):
        # dupe: 的重复判定是全索引范围的，in: 只过滤结果
        res = search(f"sizedupe: in:{self.sec}", db=self.db)
        self.assertEqual(set(self.names(res)),
                         {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap", "notes.txt"})
        res = search(f".pcap dupe:size in:{self.sec}", db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap"})
        res = search(f"dupe:size in:{self.sec}", db=self.db)
        self.assertIn("notes.txt", self.names(res))
        res = search(f"dupe: in:{self.sec}", db=self.db)
        self.assertEqual(self.names(res), [])
        res = search(f"dupe:name in:{self.sec}", db=self.db)
        self.assertEqual(self.names(res), [])
        res = search("dupe:bogus", db=self.db)
        self.assertEqual(res["count"], 0)
        self.assertTrue(any("不支持的 dupe: 参数 bogus" in w for w in res.get("warnings", [])))

    def test_dupe_modes_and_dirs_excluded(self):
        root = os.path.join(self.base, "Dup")
        for sub, name, text in (
            ("A", "x.txt", "hello"),
            ("B", "x.txt", "hello"),
            ("C", "x.txt", "hello world"),
            ("D", "y.txt", "hello"),
        ):
            os.makedirs(os.path.join(root, sub))
            with open(os.path.join(root, sub, name), "w") as fh:
                fh.write(text)
        os.makedirs(os.path.join(root, "sub"))
        os.makedirs(os.path.join(root, "E", "sub"))
        for rel in ("A/x.txt", "B/x.txt", "C/x.txt", "D/y.txt"):
            os.utime(os.path.join(root, rel), (OLD_TS, OLD_TS))
        db = os.path.join(self.base, "dup.sqlite")
        index.build_index(db, roots=[root])
        res = search("dupe:", db=db)
        self.assertEqual(set(self.names(res)), {"x.txt"})
        paths = [r["path"] for r in res["results"]]
        self.assertEqual(len(paths), 2)
        self.assertTrue(all("/A/" in p or "/B/" in p for p in paths))
        res = search("dupe:name", db=db)
        self.assertEqual(len(res["results"]), 3)
        res = search("dupe:size", db=db)
        self.assertEqual(len(res["results"]), 3)
        self.assertEqual(set(self.names(res)), {"x.txt", "y.txt"})
        res = search("folder: dupe:name", db=db)
        self.assertEqual(self.names(res), [])

    def test_legacy_sqlite_warns_for_times(self):
        import sqlite3
        legacy = os.path.join(self.base, "legacy.sqlite")
        conn = sqlite3.connect(legacy)
        conn.executescript(
            "CREATE TABLE files(path TEXT PRIMARY KEY,name TEXT NOT NULL,dir TEXT NOT NULL,"
            "name_lower TEXT NOT NULL,ext TEXT NOT NULL,is_dir INTEGER NOT NULL,"
            "size INTEGER NOT NULL,mtime REAL NOT NULL) WITHOUT ROWID;"
            "CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);"
        )
        conn.execute(
            "INSERT INTO files VALUES(?,?,?,?,?,?,?,?)",
            ("/tmp/old.txt", "old.txt", "/tmp", "old.txt", "txt", 0, 3, OLD_TS),
        )
        conn.commit()
        conn.close()
        res = search("da:today", db=legacy)
        self.assertEqual(res["count"], 0)
        self.assertTrue(any("索引版本过旧" in w for w in res.get("warnings", [])))
        res = search("old", db=legacy)
        self.assertEqual(self.names(res), ["old.txt"])
        self.assertNotIn("warnings", res)

    def test_case_startswith_endswith(self):
        res = search("case:Cling", db=self.db)
        self.assertEqual(self.names(res), ["Cling Notes.md"])
        res = search("case:CLING", db=self.db)
        self.assertEqual(self.names(res), [])
        res = search("nocase:Cling", db=self.db)
        self.assertEqual(set(self.names(res)), {"Cling Notes.md", "clinging-guide.txt"})
        res = search("startwith:report", db=self.db)
        self.assertEqual(self.names(res), ["report_2026.pdf"])
        res = search("endwith:.pcap", db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap"})
        res = search("case:startwith:CVE", db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap"})
        res = search("case:startwith:cve", db=self.db)
        self.assertEqual(self.names(res), [])
        res = search("case:endwith:.PCAP", db=self.db)
        self.assertEqual(self.names(res), [])
        res = search("case:regex:^CVE", db=self.db)
        self.assertEqual(set(self.names(res)), {"CVE-2026-1234.pcap", "CVE-2026-5678.pcap"})
        res = search("case:regex:^cve", db=self.db)
        self.assertEqual(self.names(res), [])

    def test_empty_unique_attrib(self):
        root = os.path.join(self.base, "Special")
        os.makedirs(os.path.join(root, "empty_dir"))
        os.makedirs(os.path.join(root, "full_dir"))
        os.makedirs(os.path.join(root, "A"))
        os.makedirs(os.path.join(root, "B"))
        os.makedirs(os.path.join(root, "foo"))
        files = {
            os.path.join(root, "zero.txt"): "",
            os.path.join(root, "nonempty.txt"): "x",
            os.path.join(root, ".hidden"): "x",
            os.path.join(root, "full_dir", "child.txt"): "x",
            os.path.join(root, "A", "x.txt"): "same",
            os.path.join(root, "B", "x.txt"): "same",
            os.path.join(root, "foo", "foo_inner.txt"): "x",
            os.path.join(root, "foo.txt"): "x",
        }
        for path, text in files.items():
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(text)
        db = os.path.join(self.base, "special.sqlite")
        index.build_index(db, roots=[root])
        res = search("empty:", db=db)
        self.assertEqual(set(self.names(res)), {"zero.txt", "empty_dir"})
        res = search("empty: folder:", db=db)
        self.assertEqual(self.names(res), ["empty_dir"])
        res = search("unique:name", db=db)
        names = set(self.names(res))
        self.assertIn("nonempty.txt", names)
        self.assertIn("child.txt", names)
        self.assertNotIn("x.txt", names)
        res = search("attrib:h", db=db)
        self.assertEqual(self.names(res), [".hidden"])
        res = search("attrib:!h", db=db)
        self.assertNotIn(".hidden", self.names(res))
        self.assertIn("nonempty.txt", self.names(res))
        res = search("attrib:d", db=db)
        self.assertIn("empty_dir", self.names(res))
        self.assertIn("full_dir", self.names(res))
        self.assertNotIn("nonempty.txt", self.names(res))
        res = search("attrib:r", db=db)
        self.assertEqual(res["count"], 0)
        self.assertTrue(any("不支持的 attrib: r" in w for w in res.get("warnings", [])))

    def test_extension_and_exclude(self):
        res = search(".pdf !draft", db=self.db)
        self.assertEqual(self.names(res), ["report_2026.pdf"])

    def test_in_dir_and_ranking(self):
        res = search("clg in:" + self.downloads, db=self.db)
        self.assertEqual(self.names(res), ["clg-setup.dmg"])
        res_multi = search("in:" + self.docs + "," + self.downloads, db=self.db)
        names_multi = set(self.names(res_multi))
        self.assertIn("clinging-guide.txt", names_multi)
        self.assertIn("clg-setup.dmg", names_multi)
        res2 = search("report", db=self.db)
        self.assertEqual(self.names(res2)[0], "report_2026.pdf")

    def test_quoted_literal_and_phrase(self):
        res = search('"final report"', db=self.db)
        self.assertEqual(self.names(res), ["final report.txt"])
        res = search("'2026 in:" + self.docs, db=self.db)
        self.assertEqual(self.names(res), ["report_2026.pdf"])

    def test_folder_only(self):
        res = search("folder:docs", db=self.db)
        self.assertEqual(self.names(res), ["Docs"])

    def test_limit_and_json_shape(self):
        res = search("a", limit=2, db=self.db)
        self.assertEqual(len(res["results"]), 2)
        self.assertEqual(res["count"], 2)
        for key in ("query", "count", "total", "elapsedMs", "results"):
            self.assertIn(key, res)
        self.assertIsInstance(res["elapsedMs"], float)
        self.assertGreaterEqual(res["total"], res["count"])
        res_all = search("a", limit=None, db=self.db)
        self.assertEqual(res_all["count"], res_all["total"])
        self.assertEqual(res_all["total"], res["total"])
        self.assertGreater(res_all["count"], 2)

    def test_missing_index(self):
        with self.assertRaises(IndexMissing):
            search("x", db=os.path.join(self.base, "nope.sqlite"))


class ContentTests(FixtureBase):
    def test_deep_and_or_and_exclude(self):
        res = search(f"in:{self.docs} [alpha beta]", db=self.db, deep=True)
        names = set(self.names(res))
        self.assertEqual(names, {"clinging-guide.txt", "final report.txt"})

        res = search(f"in:{self.docs} [gamma|beta]", db=self.db, deep=True)
        names = set(self.names(res))
        self.assertEqual(names, {"clinging-guide.txt", "Cling Notes.md", "draft-report.pdf", "final report.txt"})

        res = search(f"in:{self.docs} [alpha] [!old]", db=self.db, deep=True)
        self.assertEqual(set(self.names(res)),
                         {"clinging-guide.txt", "report_2026.pdf", "budget.xlsx", "final report.txt"})

    def test_only_exclude_deep(self):
        res = search(f"in:{self.downloads} [!alpha]", db=self.db, deep=True)
        self.assertEqual(self.names(res), ["clg-setup.dmg"])

    def test_name_and_content_combined(self):
        res = search(f"report in:{self.docs} [beta]", db=self.db, deep=True)
        self.assertEqual(self.names(res), ["final report.txt"])

    def test_deep_options_env(self):
        keys = ("CLINGX_DEEP_MAX_SIZE", "CLINGX_DEEP_ROOTS", "CLINGX_RG_ARGS")
        old = {k: os.environ.get(k) for k in keys}
        try:
            os.environ["CLINGX_DEEP_MAX_SIZE"] = "1"
            res = search(f"in:{self.docs} [alpha]", db=self.db, deep=True)
            self.assertEqual(res["count"], 0)
            os.environ.pop("CLINGX_DEEP_MAX_SIZE", None)

            os.environ["CLINGX_RG_ARGS"] = "--glob\n*.md"
            res = search(f"in:{self.docs} [beta]", db=self.db, deep=True)
            self.assertEqual(self.names(res), ["Cling Notes.md"])
            os.environ.pop("CLINGX_RG_ARGS", None)

            os.environ["CLINGX_DEEP_ROOTS"] = self.docs
            res = search("[alpha]", db=self.db, deep=True)
            names = set(self.names(res))
            self.assertEqual(names, {"clinging-guide.txt", "report_2026.pdf",
                                     "budget.xlsx", "final report.txt"})
        finally:
            for k, v in old.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v

    def test_spotlight_expression(self):
        q = parse_query('x [alpha beta | "gamma delta"] [!old]')
        expr = content.group_expression(q.content_groups[0])
        self.assertIn('(kMDItemTextContent == "*alpha*"cd) && (kMDItemTextContent == "*beta*"cd)', expr)
        self.assertIn('(kMDItemTextContent == "*gamma delta*"cd)', expr)
        expr2 = content.group_expression(q.content_groups[1])
        self.assertIn('(kMDItemTextContent == "*old*"cd)', expr2)

    def test_spotlight_path_pipeline(self):
        q = parse_query(f"in:{self.docs} [alpha]")
        fake = {os.path.join(self.docs, "report_2026.pdf"), os.path.join(self.docs, "budget.xlsx")}
        with mock.patch.object(content, "search_group", return_value=fake):
            res = search(f"in:{self.docs} [alpha]", db=self.db)
        self.assertEqual(set(self.names(res)), {"report_2026.pdf", "budget.xlsx"})


class ServerTests(FixtureBase):
    def setUp(self):
        super().setUp()
        self._old_quiet = os.environ.get("CLINGX_QUIET")
        os.environ["CLINGX_QUIET"] = "1"
        self.config = server.ServerConfig(db=self.db, token="secret")
        self.httpd = server.create_server("127.0.0.1", 0, self.config)
        self.port = self.httpd.server_address[1]
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()
        self.base_url = f"http://127.0.0.1:{self.port}"

    def tearDown(self):
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=5)
        if self._old_quiet is None:
            os.environ.pop("CLINGX_QUIET", None)
        else:
            os.environ["CLINGX_QUIET"] = self._old_quiet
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
        req = urllib.request.Request(self.base_url + path, data=body, headers=headers or {}, method="POST")
        try:
            with urllib.request.urlopen(req, timeout=10) as resp:
                return resp.status, resp.read(), dict(resp.headers)
        except urllib.error.HTTPError as exc:
            data = exc.read()
            exc.close()
            return exc.code, data, dict(exc.headers)

    def test_healthz_no_token(self):
        status, body, _ = self.get("/healthz")
        self.assertEqual(status, 200)
        self.assertTrue(json.loads(body)["ok"])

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
        status, body, headers = self.post("/api/auth", b"", {"X-Token": "wrong"})
        self.assertEqual(status, 403)
        status, body, headers = self.post("/api/auth", b"", {"X-Token": "secret"})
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

    def test_token_header_and_cookie(self):
        status, body, _ = self.get("/api/search?q=clg", headers={"X-Token": "secret"})
        self.assertEqual(status, 200)
        status, body, _ = self.get("/api/search?q=clg", headers={"Cookie": "clingx_token=secret"})
        self.assertEqual(status, 200)

    def test_download(self):
        target = os.path.join(self.docs, "clinging-guide.txt")
        import urllib.parse

        url = "/download?path=" + urllib.parse.quote(target)
        status, body, headers = self.get(url, headers={"X-Token": "secret"})
        self.assertEqual(status, 200)
        self.assertEqual(body, b"alpha beta gamma\n")
        self.assertIn("attachment", headers.get("Content-Disposition", ""))
        status, _, _ = self.get(url)
        self.assertEqual(status, 403)
        status, _, _ = self.get(
            "/download?path=" + urllib.parse.quote(target), headers={"Cookie": "clingx_token=secret"})
        self.assertEqual(status, 200)
        status, _, _ = self.get(
            "/download?path=" + urllib.parse.quote("/nonexistent/xyz"), headers={"X-Token": "secret"})
        self.assertEqual(status, 404)
        # 索引之外的文件（哪怕存在且可读）也不能下载
        status, _, _ = self.get(
            "/download?path=" + urllib.parse.quote(self.db), headers={"X-Token": "secret"})
        self.assertEqual(status, 403)

    def test_download_rejects_symlink_replacement(self):
        import urllib.parse

        target = os.path.join(self.docs, "clinging-guide.txt")
        with open(target, "rb") as fh:
            orig = fh.read()
        try:
            os.remove(target)
            os.symlink(self.db, target)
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
            index.build_index(self.db, roots=[self.base])
            os.remove(victim)
            os.rmdir(live)
            os.symlink(secret_dir, live)
            url = "/download?path=" + urllib.parse.quote(victim)
            status, _, _ = self.get(url, headers={"X-Token": "secret"})
            self.assertEqual(status, 403)

    def test_zip(self):
        import urllib.parse

        paths = [os.path.join(self.docs, "clinging-guide.txt"), os.path.join(self.docs, "report_2026.pdf")]
        body = json.dumps({"paths": paths}).encode()
        status, data, headers = self.post("/api/zip", body, {"Content-Type": "application/json", "X-Token": "secret"})
        self.assertEqual(status, 200)
        self.assertEqual(headers.get("Content-Type"), "application/zip")
        with zipfile.ZipFile(io.BytesIO(data)) as zf:
            names = set(zf.namelist())
            self.assertEqual(names, {"clinging-guide.txt", "report_2026.pdf"})
            self.assertEqual(zf.read("clinging-guide.txt"), b"alpha beta gamma\n")
            self.assertTrue(all(i.compress_type == zipfile.ZIP_DEFLATED for i in zf.infolist()))
        status, _, _ = self.post("/api/zip", body, {"Content-Type": "application/json"})
        self.assertEqual(status, 403)
        outside = json.dumps({"paths": [self.db]}).encode()
        status, _, _ = self.post("/api/zip", outside, {"X-Token": "secret"})
        self.assertEqual(status, 403)

    def test_zip_name_collision(self):
        other = os.path.join(self.downloads, "clinging-guide.txt")
        with open(other, "w", encoding="utf-8") as fh:
            fh.write("other\n")
        index.build_index(self.db, roots=[self.base])
        paths = [os.path.join(self.docs, "clinging-guide.txt"), other]
        status, data, _ = self.post("/api/zip", json.dumps({"paths": paths}).encode(),
                                    {"X-Token": "secret"})
        self.assertEqual(status, 200)
        with zipfile.ZipFile(io.BytesIO(data)) as zf:
            self.assertEqual(len(zf.namelist()), 2)

    def test_server_rejects_non_loopback(self):
        with self.assertRaises(ValueError):
            server.create_server("0.0.0.0", 0, self.config)
        self.assertTrue(server.is_loopback_host("127.0.0.1"))
        self.assertTrue(server.is_loopback_host("localhost"))
        self.assertTrue(server.is_loopback_host("::1"))
        self.assertFalse(server.is_loopback_host("0.0.0.0"))

    def test_server_binds_ipv6_loopback(self):
        for host in ("::1", "[::1]"):
            httpd = server.create_server(host, 0, self.config)
            try:
                self.assertIn(":", httpd.server_address[0])
            finally:
                httpd.server_close()


class PrivacyTests(unittest.TestCase):
    def test_no_outbound_network_clients(self):
        files = [os.path.join(ROOT, "helper", "main.swift")]
        for sub in ("rust/src", "clingx"):
            base = os.path.join(ROOT, sub)
            for name in os.listdir(base):
                if name.endswith((".rs", ".py")):
                    files.append(os.path.join(base, name))
        forbidden = ("URLSession", "URLRequest", "api.github.com",
                     "releases/latest", "reqwest", "ureq")
        for path in files:
            with open(path, encoding="utf-8") as fh:
                text = fh.read()
            for term in forbidden:
                self.assertNotIn(term, text, f"{term} found in {path}")


class CliTests(FixtureBase):
    def test_cli_search_json(self):
        env = dict(os.environ, CLINGX_DB=self.db)
        proc = subprocess.run([os.path.join(ROOT, "bin", "clingx-py"), "search", "clinging", "--json"],
                              capture_output=True, text=True, env=env)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        data = json.loads(proc.stdout)
        self.assertIn("clinging-guide.txt", [r["name"] for r in data["results"]])

    def test_cli_search_missing_index(self):
        env = dict(os.environ, CLINGX_DB=os.path.join(self.base, "none.sqlite"))
        proc = subprocess.run([os.path.join(ROOT, "bin", "clingx-py"), "search", "x"],
                              capture_output=True, text=True, env=env)
        self.assertEqual(proc.returncode, 2)
        self.assertIn("clingx index build", proc.stderr)

    def test_cli_index_stats(self):
        env = dict(os.environ, CLINGX_DB=self.db)
        proc = subprocess.run([os.path.join(ROOT, "bin", "clingx-py"), "index", "stats"],
                              capture_output=True, text=True, env=env)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("文件", proc.stdout)


if __name__ == "__main__":
    unittest.main()
