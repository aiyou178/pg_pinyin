"""Integration and upgrade tests for 0.0.11 roadmap capabilities.

Covers:
  - Genuine 0.0.8 -> 0.0.11 and 0.0.10 -> 0.0.11 upgrades (with & without pg_search)
  - Fresh vs upgraded catalog parity for all 20 new 0.0.11 functions
  - Frozen zero-copy dictionary fast path & smooth merge/sync/reset + suffix reconciliation
  - Held-out polyphone & domain accuracy + BM25 retrieval
  - English stemming, diacritic/fullwidth folding, and possessives
  - Opt-in positional initials & entity-protected conservative filtered pinyin
  - Standalone SQL examples (examples/01..05*.sql) executed without pg_search
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import unittest
import uuid

import psycopg
from psycopg import sql
from psycopg.conninfo import make_conninfo


ROOT = Path(__file__).resolve().parents[1]
POLYPHONE_FIXTURE = ROOT / "test/fixtures/pinyin_polyphone_domain_eval.json"
EXAMPLES_DIR = ROOT / "examples"

NEW_VERSION = "0.0.11"
ROADMAP_0_0_11_SIGNATURES = (
    "public.pinyin_english_stem(text)",
    "public.pinyin_english_normalize(text,boolean)",
    "public.pinyin_word_romanize_english(text,boolean)",
    "public.pinyin_word_romanize_english(text,text,boolean)",
    "public.pinyin_word_romanize_english_batch(text[],boolean)",
    "public.pinyin_word_romanize_english_batch(text[],text,boolean)",
    "public.pinyin_initials(text)",
    "public.pinyin_initials(text,text)",
    "public.pinyin_initials_batch(text[])",
    "public.pinyin_initials_batch(text[],text)",
    "public.pinyin_initials_query_tokens(text)",
    "public.pinyin_initials_phrase(text,integer)",
    "public.pinyin_word_romanize_filtered(text)",
    "public.pinyin_word_romanize_filtered(text,text)",
    "public.pinyin_word_romanize_filtered_batch(text[])",
    "public.pinyin_word_romanize_filtered_batch(text[],text)",
    "public.pinyin_dictionary_status()",
    "public.pinyin_upgrade_dictionary(text)",
    "public.pinyin_suffix_dictionary_status(text)",
    "public.pinyin_reconcile_suffix_dictionary(text,boolean)",
)


def plan_nodes(node):
    yield node
    for child in node.get("Plans", []):
        yield from plan_nodes(child)


@unittest.skipUnless(
    os.environ.get("TEST_UPGRADE_DSN"),
    "set TEST_UPGRADE_DSN after installing baseline and 0.0.11 SQL files",
)
class RoadmapUpgradeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.admin_url = os.environ["TEST_UPGRADE_DSN"]
        with psycopg.connect(cls.admin_url, autocommit=True) as connection:
            cls.versions = {
                row[0]
                for row in connection.execute(
                    "SELECT version FROM pg_available_extension_versions "
                    "WHERE name = 'pg_pinyin'"
                )
            }
            if NEW_VERSION not in cls.versions:
                raise RuntimeError(
                    f"missing {NEW_VERSION} installation SQL; available: {sorted(cls.versions)}"
                )
            cls.has_pg_search = connection.execute(
                "SELECT EXISTS(SELECT 1 FROM pg_available_extensions WHERE name = 'pg_search')"
            ).fetchone()[0]

    def database(self, label: str, version: str, with_search: bool) -> str:
        if with_search and not self.has_pg_search:
            self.skipTest("pg_search is not available")
        name = f"pinyin_roadmap_{label}_{uuid.uuid4().hex[:10]}"
        url = make_conninfo(self.admin_url, dbname=name)
        with psycopg.connect(self.admin_url, autocommit=True) as connection:
            connection.execute(
                sql.SQL("CREATE DATABASE {} TEMPLATE template0").format(sql.Identifier(name))
            )
        self.addCleanup(self.drop_database, name)
        with psycopg.connect(url, autocommit=True) as connection:
            if with_search:
                connection.execute("CREATE EXTENSION pg_search CASCADE")
            connection.execute(
                sql.SQL("CREATE EXTENSION pg_pinyin VERSION {}").format(sql.Literal(version))
            )
        return url

    def drop_database(self, name: str):
        with psycopg.connect(self.admin_url, autocommit=True) as connection:
            connection.execute(
                sql.SQL("DROP DATABASE {} WITH (FORCE)").format(sql.Identifier(name))
            )

    @staticmethod
    def owned_function_oids(connection):
        return dict(
            connection.execute(
                "SELECT p.oid::regprocedure::text, p.oid "
                "FROM pg_proc p JOIN pg_depend d ON d.classid = 'pg_proc'::regclass "
                "AND d.objid = p.oid AND d.deptype = 'e' "
                "AND d.refclassid = 'pg_extension'::regclass "
                "JOIN pg_extension e ON e.oid = d.refobjid "
                "WHERE e.extname = 'pg_pinyin'"
            ).fetchall()
        )

    @staticmethod
    def roadmap_catalog(connection):
        placeholders = ", ".join(["%s::regprocedure"] * len(ROADMAP_0_0_11_SIGNATURES))
        return connection.execute(
            "SELECT p.oid::regprocedure::text, pg_get_function_arguments(p.oid), "
            "pg_get_function_result(p.oid), p.proparallel, p.provolatile, "
            "p.proisstrict, p.pronargdefaults, l.lanname, e.extname "
            "FROM pg_proc p JOIN pg_language l ON l.oid = p.prolang "
            "LEFT JOIN pg_depend d ON d.classid = 'pg_proc'::regclass "
            "AND d.objid = p.oid AND d.deptype = 'e' "
            "AND d.refclassid = 'pg_extension'::regclass "
            "LEFT JOIN pg_extension e ON e.oid = d.refobjid "
            f"WHERE p.oid IN ({placeholders}) "
            "ORDER BY p.oid::regprocedure::text",
            ROADMAP_0_0_11_SIGNATURES,
        ).fetchall()

    @staticmethod
    def initials_phrase_def(connection):
        return connection.execute(
            "SELECT pg_get_functiondef('public.pinyin_initials_phrase(text,integer)'::regprocedure)"
        ).fetchone()[0]

    def assert_upgrade_path(self, start_version: str, with_search: bool):
        if start_version not in self.versions:
            self.skipTest(f"baseline version {start_version} SQL not installed")
        upgraded_url = self.database(
            f"upg_{start_version.replace('.', '_')}_{'s' if with_search else 'n'}",
            start_version,
            with_search,
        )
        with psycopg.connect(upgraded_url, autocommit=True) as connection:
            old_oids = self.owned_function_oids(connection)
            # Because the installed shared library is already 0.0.11, simulate
            # pre-0.0.11 base table state alongside user custom rows before upgrade.
            connection.execute("DELETE FROM pinyin.pinyin_words WHERE word = '莞城'")
            connection.execute(
                "UPDATE pinyin.pinyin_words SET pinyin = 'le ling' WHERE word = '乐陵'"
            )
            connection.execute(
                "UPDATE pinyin.pinyin_words SET pinyin = 'le ling shi' WHERE word = '乐陵市'"
            )
            connection.execute(
                "INSERT INTO pinyin.pinyin_words(word, pinyin) VALUES ('自定义升级词', 'zi ding yi sheng ji ci')"
            )
            connection.execute(
                "CREATE TABLE pinyin.pinyin_words_upg_biz (word text PRIMARY KEY, pinyin text NOT NULL)"
            )
            connection.execute(
                "INSERT INTO pinyin.pinyin_words_upg_biz VALUES ('银行', 'yin hang'), ('重庆', 'zhong qing')"
            )

            connection.execute(
                sql.SQL("ALTER EXTENSION pg_pinyin UPDATE TO {}").format(sql.Literal(NEW_VERSION))
            )
            new_oids = self.owned_function_oids(connection)
            self.assertEqual({k: new_oids.get(k) for k in old_oids}, old_oids)
            upgraded_catalog = self.roadmap_catalog(connection)
            self.assertEqual(len(upgraded_catalog), len(ROADMAP_0_0_11_SIGNATURES))
            upgraded_init_def = self.initials_phrase_def(connection)

            # Upgraded DB must default to dirty = true / frozen_active = false.
            status = connection.execute(
                "SELECT embedded_digest, installed_digest, is_modified, frozen_active, suffix_tables "
                "FROM public.pinyin_dictionary_status()"
            ).fetchone()
            self.assertEqual(len(status[0]), 64)
            self.assertIsNone(status[1])
            self.assertTrue(status[2])
            self.assertFalse(status[3])
            self.assertIn("pinyin_words_upg_biz", status[4])
            self.assertEqual(
                connection.execute("SELECT public.pinyin_word_romanize('自定义升级词')").fetchone()[0],
                "zi ding yi sheng ji ci",
            )

            # Transactional merge adds new 0.0.11 words without losing custom words.
            merge_rows = {
                row[0]: row[1:]
                for row in connection.execute("SELECT * FROM public.pinyin_upgrade_dictionary('merge')")
            }
            self.assertGreater(merge_rows["pinyin_words"][0], 0)
            self.assertGreaterEqual(merge_rows["pinyin_words"][3], 1)
            self.assertFalse(merge_rows["pinyin_words"][5])
            self.assertEqual(
                connection.execute("SELECT public.pinyin_word_romanize('自定义升级词')").fetchone()[0],
                "zi ding yi sheng ji ci",
            )
            self.assertEqual(
                connection.execute("SELECT public.pinyin_word_romanize('莞城')").fetchone()[0],
                "guan cheng",
            )

            # Sync updates curated base readings (e.g. 乐陵 -> la ling) while keeping custom word.
            sync_rows = {
                row[0]: row[1:]
                for row in connection.execute("SELECT * FROM public.pinyin_upgrade_dictionary('sync')")
            }
            self.assertEqual(
                connection.execute("SELECT public.pinyin_word_romanize('乐陵市')").fetchone()[0],
                "la ling shi",
            )
            self.assertEqual(
                connection.execute("SELECT public.pinyin_word_romanize('自定义升级词')").fetchone()[0],
                "zi ding yi sheng ji ci",
            )
            self.assertGreaterEqual(sync_rows["pinyin_words"][3], 1)

            # Suffix audit & prune keeps overrides and removes redundant rows.
            suffix_status = connection.execute(
                "SELECT suffix, table_name, kind, total_rows, redundant_rows, override_rows "
                "FROM public.pinyin_suffix_dictionary_status(NULL)"
            ).fetchall()
            self.assertEqual(
                suffix_status,
                [("upg_biz", "pinyin_words_upg_biz", "words", 2, 1, 1)],
            )
            dry_run = connection.execute(
                "SELECT * FROM public.pinyin_reconcile_suffix_dictionary('upg_biz', false)"
            ).fetchall()
            self.assertEqual(dry_run, [("pinyin_words_upg_biz", 2, 1, 1, 0)])
            pruned = connection.execute(
                "SELECT * FROM public.pinyin_reconcile_suffix_dictionary('upg_biz', true)"
            ).fetchall()
            self.assertEqual(pruned, [("pinyin_words_upg_biz", 2, 1, 1, 1)])
            self.assertEqual(
                connection.execute("SELECT public.pinyin_word_romanize('重庆', 'upg_biz')").fetchone()[0],
                "zhong qing",
            )

            # Reset restores pure embedded baseline and enables frozen fast path.
            reset_rows = {
                row[0]: row[1:]
                for row in connection.execute("SELECT * FROM public.pinyin_upgrade_dictionary('reset')")
            }
            self.assertTrue(reset_rows["pinyin_words"][5])
            after_reset = connection.execute(
                "SELECT is_modified, frozen_active, installed_digest = embedded_digest "
                "FROM public.pinyin_dictionary_status()"
            ).fetchone()
            self.assertEqual(after_reset, (False, True, True))

            # Rollback safety: aborted upgrade or DML restores frozen state cleanly.
            with connection.transaction(force_rollback=True):
                connection.execute(
                    "INSERT INTO pinyin.pinyin_words(word, pinyin) VALUES ('回滚词', 'hui gun ci')"
                )
                self.assertEqual(
                    connection.execute(
                        "SELECT frozen_active FROM public.pinyin_dictionary_status()"
                    ).fetchone()[0],
                    False,
                )
                self.assertEqual(
                    connection.execute("SELECT public.pinyin_word_romanize('回滚词')").fetchone()[0],
                    "hui gun ci",
                )
            self.assertEqual(
                connection.execute(
                    "SELECT frozen_active FROM public.pinyin_dictionary_status()"
                ).fetchone()[0],
                True,
            )

        fresh_url = self.database(
            f"fresh_{start_version.replace('.', '_')}_{'s' if with_search else 'n'}",
            NEW_VERSION,
            with_search,
        )
        with psycopg.connect(fresh_url, autocommit=True) as connection:
            self.assertEqual(self.roadmap_catalog(connection), upgraded_catalog)
            self.assertEqual(self.initials_phrase_def(connection), upgraded_init_def)
            self.assertEqual(
                connection.execute(
                    "SELECT is_modified, frozen_active, installed_digest = embedded_digest "
                    "FROM public.pinyin_dictionary_status()"
                ).fetchone(),
                (False, True, True),
            )
            if not with_search:
                with self.assertRaisesRegex(
                    psycopg.errors.RaiseException,
                    "pinyin_initials_phrase requires CREATE EXTENSION pg_search",
                ):
                    connection.execute("SELECT public.pinyin_initials_phrase('zgyh')")

    def test_upgrade_0_0_8_to_0_0_11_without_pg_search(self):
        self.assert_upgrade_path("0.0.8", False)

    def test_upgrade_0_0_8_to_0_0_11_with_pg_search(self):
        self.assert_upgrade_path("0.0.8", True)

    def test_upgrade_0_0_10_to_0_0_11_without_pg_search(self):
        self.assert_upgrade_path("0.0.10", False)

    def test_upgrade_0_0_10_to_0_0_11_with_pg_search(self):
        self.assert_upgrade_path("0.0.10", True)

    def test_missing_native_search_api_stub_for_initials_phrase(self):
        if not self.has_pg_search or "0.0.10" not in self.versions:
            self.skipTest("requires pg_search and 0.0.10 baseline")
        for start in ("0.0.10", NEW_VERSION):
            with self.subTest(start=start):
                url = self.database("old_init_api", "0.0.10", True)
                with psycopg.connect(url, autocommit=True) as connection:
                    connection.execute(
                        "ALTER FUNCTION pdb.phrase_array(text[]) RENAME TO phrase_array_hidden"
                    )
                    if start == NEW_VERSION:
                        connection.execute("DROP EXTENSION pg_pinyin CASCADE")
                        connection.execute(
                            sql.SQL("CREATE EXTENSION pg_pinyin VERSION {}").format(
                                sql.Literal(NEW_VERSION)
                            )
                        )
                    else:
                        connection.execute(
                            sql.SQL("ALTER EXTENSION pg_pinyin UPDATE TO {}").format(
                                sql.Literal(NEW_VERSION)
                            )
                        )
                    with self.assertRaisesRegex(
                        psycopg.errors.FeatureNotSupported, "upgrade pg_search"
                    ):
                        connection.execute("SELECT public.pinyin_initials_phrase('zgyh')")


@unittest.skipUnless(
    os.environ.get("PG_LOADER_TESTS") == "1" and os.environ.get("PGURL"),
    "enable PG_LOADER_TESTS=1 and PGURL for isolated PostgreSQL feature tests",
)
class RoadmapFeatureIntegrationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.admin_url = os.environ["PGURL"]
        with psycopg.connect(cls.admin_url, autocommit=True) as connection:
            cls.has_pg_search = connection.execute(
                "SELECT EXISTS(SELECT 1 FROM pg_available_extensions WHERE name = 'pg_search')"
            ).fetchone()[0]

    def make_db(self, label: str, with_search: bool) -> str:
        if with_search and not self.has_pg_search:
            self.skipTest("pg_search is not available")
        name = f"pinyin_feat_{label}_{uuid.uuid4().hex[:10]}"
        url = make_conninfo(self.admin_url, dbname=name)
        with psycopg.connect(self.admin_url, autocommit=True) as connection:
            connection.execute(
                sql.SQL("CREATE DATABASE {} TEMPLATE template0").format(sql.Identifier(name))
            )
        self.addCleanup(self.drop_db, name)
        with psycopg.connect(url, autocommit=True) as connection:
            if with_search:
                connection.execute("CREATE EXTENSION pg_search CASCADE")
            connection.execute("CREATE EXTENSION pg_pinyin")
        return url

    def drop_db(self, name: str):
        with psycopg.connect(self.admin_url, autocommit=True) as connection:
            connection.execute(
                sql.SQL("DROP DATABASE {} WITH (FORCE)").format(sql.Identifier(name))
            )

    def test_polyphone_domain_heldout_accuracy_and_bm25(self):
        cases = json.loads(POLYPHONE_FIXTURE.read_text(encoding="utf-8"))
        url = self.make_db("polyphone", self.has_pg_search)
        with psycopg.connect(url, autocommit=True) as connection:
            for case in cases:
                actual = connection.execute(
                    "SELECT public.pinyin_word_romanize(%s)", (case["text"],)
                ).fetchone()[0]
                self.assertEqual(actual, case["expected"], case)

            if self.has_pg_search:
                connection.execute(
                    "CREATE TABLE poly_docs (id integer PRIMARY KEY, title text NOT NULL, "
                    "pinyin text GENERATED ALWAYS AS (public.pinyin_word_romanize(title)) STORED)"
                )
                for idx, case in enumerate(cases, start=1):
                    connection.execute(
                        "INSERT INTO poly_docs(id, title) VALUES (%s, %s)",
                        (idx, case["text"]),
                    )
                connection.execute(
                    "CREATE INDEX poly_docs_bm25 ON poly_docs "
                    "USING paradedb (id, (pinyin::pdb.whitespace))"
                )
                for idx, case in enumerate(cases, start=1):
                    hits = [
                        row[0]
                        for row in connection.execute(
                            "SELECT id FROM poly_docs "
                            "WHERE pinyin @@@ public.pinyin_regex_phrase_mode(%s, 'auto', 2)",
                            (case["query"],),
                        ).fetchall()
                    ]
                    self.assertIn(idx, hits, f"query={case['query']} missed doc {idx}")

    def test_standalone_examples_run_without_pg_search(self):
        url = self.make_db("examples", with_search=False)
        example_files = sorted(EXAMPLES_DIR.glob("*.sql"))
        self.assertGreaterEqual(len(example_files), 5)
        with psycopg.connect(url, autocommit=True) as connection:
            self.assertFalse(
                connection.execute(
                    "SELECT EXISTS(SELECT 1 FROM pg_extension WHERE extname = 'pg_search')"
                ).fetchone()[0]
            )
        for example_file in example_files:
            with self.subTest(example=example_file.name):
                proc = subprocess.run(
                    ["psql", url, "-v", "ON_ERROR_STOP=1", "-f", str(example_file)],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(
                    proc.returncode,
                    0,
                    f"{example_file.name} failed:\nstdout:\n{proc.stdout}\nstderr:\n{proc.stderr}",
                )

    def test_parallel_read_only_new_status_and_initials_helpers(self):
        url = self.make_db("parallel", self.has_pg_search)
        with psycopg.connect(url, autocommit=True) as connection:
            connection.execute(
                "CREATE TABLE roadmap_parallel_probe AS "
                "SELECT '中国银行的信用卡 running'::text AS value, "
                "'zgyh'::text AS init_q FROM generate_series(1, 50000)"
            )
            connection.execute("ALTER TABLE roadmap_parallel_probe SET (parallel_workers = 2)")
            connection.execute("ANALYZE roadmap_parallel_probe")

            connection.execute("BEGIN READ ONLY")
            try:
                for setting in (
                    "max_parallel_workers_per_gather=2",
                    "min_parallel_table_scan_size=0",
                    "parallel_setup_cost=0",
                    "parallel_tuple_cost=0",
                    "jit=off",
                ):
                    connection.execute("SET LOCAL " + setting)
                self.assertTrue(
                    connection.execute("SELECT pg_current_xact_id_if_assigned() IS NULL").fetchone()[0]
                )
                status_row = connection.execute(
                    "SELECT frozen_active FROM public.pinyin_dictionary_status()"
                ).fetchone()
                self.assertEqual(status_row, (True,))
                connection.execute("SELECT * FROM public.pinyin_suffix_dictionary_status(NULL)").fetchall()
                self.assertTrue(
                    connection.execute("SELECT pg_current_xact_id_if_assigned() IS NULL").fetchone()[0]
                )

                queries = [
                    "SELECT count(*) FROM roadmap_parallel_probe "
                    "WHERE public.pinyin_initials(value) = 'z g y h d x y k r'",
                    "SELECT count(*) FROM roadmap_parallel_probe "
                    "WHERE public.pinyin_word_romanize_english(value, true) = 'zhong guo yin hang de xin yong ka run'",
                    "SELECT count(*) FROM roadmap_parallel_probe "
                    "WHERE public.pinyin_word_romanize_filtered(value) = 'zhong guo yin hang xin yong ka running'",
                    "SELECT count(*) FROM roadmap_parallel_probe "
                    "WHERE public.pinyin_initials_query_tokens(init_q) = ARRAY['z','g','y','h']",
                ]
                if self.has_pg_search:
                    queries.append(
                        "SELECT count(*) FROM roadmap_parallel_probe "
                        "WHERE public.pinyin_initials_phrase(init_q)::text <> pdb.empty()::text"
                    )
                for query in queries:
                    plan = connection.execute("EXPLAIN (ANALYZE, FORMAT JSON) " + query).fetchone()[0][0]["Plan"]
                    nodes = list(plan_nodes(plan))
                    self.assertGreater(sum(node.get("Workers Launched", 0) for node in nodes), 0)
                    self.assertEqual(connection.execute(query).fetchone()[0], 50000)
                    self.assertTrue(
                        connection.execute("SELECT pg_current_xact_id_if_assigned() IS NULL").fetchone()[0]
                    )
            finally:
                connection.execute("ROLLBACK")


if __name__ == "__main__":
    unittest.main()
