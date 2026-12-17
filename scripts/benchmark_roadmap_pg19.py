#!/usr/bin/env python3
"""Comprehensive roadmap benchmark & evaluation harness for PG19 + pg_search 0.28.1.

Evaluates:
  - Candidate 1: Business Top-1 / Recall@1 / Recall@10 / MRR@10 / nDCG@10 / Zero-hit / Latency
  - Candidate 2: Optional positional initials side field recall, false positives, latency, build time & index bytes
  - Candidate 4: Held-out polyphone & domain reading accuracy + BM25 retrieval
  - Candidate 5: Opt-in entity/POS-protected filtered pinyin token reduction, index bytes & recall impact
  - Item 4:      English stemming / diacritic / possessive normalization recall
  - Item 6:      Frozen zero-copy fast path vs live SPI-loaded dictionary (cold start, warm, backend RSS)

Writes raw artifacts outside the repository (default: /tmp/pg-pinyin-roadmap-bench).
"""

from __future__ import annotations

import argparse
import json
import math
import os
from pathlib import Path
import statistics
import time
import uuid

import psycopg
from psycopg import sql
from psycopg.conninfo import make_conninfo

ROOT = Path(__file__).resolve().parents[1]
BUSINESS_FIXTURE = ROOT / "test/fixtures/pinyin_business_eval.json"
POLYPHONE_FIXTURE = ROOT / "test/fixtures/pinyin_polyphone_domain_eval.json"


def read_proc_rss_kib(pid: int) -> int | None:
    status_path = Path(f"/proc/{pid}/status")
    if not status_path.exists():
        return None
    for line in status_path.read_text(encoding="utf-8", errors="ignore").splitlines():
        if line.startswith("VmRSS:"):
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                return int(parts[1])
    return None


def dcg_at_k(relevances: list[int], k: int = 10) -> float:
    return sum((2**rel - 1) / math.log2(idx + 2) for idx, rel in enumerate(relevances[:k]))


def compute_ir_metrics(
    per_query_hits: list[tuple[dict[int, int], list[int], float]],
) -> dict[str, float]:
    n = len(per_query_hits)
    if n == 0:
        return {}
    r1 = 0
    r10 = 0
    zero_hits = 0
    mrr_sum = 0.0
    ndcg_sum = 0.0
    fp_sum = 0.0
    latencies = []
    for rel_map, returned_ids, latency_ms in per_query_hits:
        latencies.append(latency_ms)
        top10 = returned_ids[:10]
        if not top10:
            zero_hits += 1
        if top10 and top10[0] in rel_map:
            r1 += 1
        if any(doc_id in rel_map for doc_id in top10):
            r10 += 1
        for rank, doc_id in enumerate(top10, start=1):
            if doc_id in rel_map:
                mrr_sum += 1.0 / rank
                break
        actual_rels = [rel_map.get(doc_id, 0) for doc_id in top10]
        ideal_rels = sorted(rel_map.values(), reverse=True)
        idcg = dcg_at_k(ideal_rels, 10)
        ndcg_sum += (dcg_at_k(actual_rels, 10) / idcg) if idcg > 0 else 0.0
        if top10:
            fp_sum += sum(1 for doc_id in top10 if doc_id not in rel_map) / len(top10)

    latencies.sort()
    p50 = statistics.median(latencies)
    p95 = latencies[min(len(latencies) - 1, int(math.ceil(0.95 * len(latencies))) - 1)]
    return {
        "queries": n,
        "recall_at_1": round(r1 / n, 4),
        "recall_at_10": round(r10 / n, 4),
        "mrr_at_10": round(mrr_sum / n, 4),
        "ndcg_at_10": round(ndcg_sum / n, 4),
        "zero_hit_rate": round(zero_hits / n, 4),
        "top10_fp_rate": round(fp_sum / n, 4),
        "p50_ms": round(p50, 3),
        "p95_ms": round(p95, 3),
    }


def create_temp_db(admin_dsn: str, prefix: str) -> tuple[str, str]:
    name = f"{prefix}_{uuid.uuid4().hex[:10]}"
    url = make_conninfo(admin_dsn, dbname=name)
    with psycopg.connect(admin_dsn, autocommit=True) as conn:
        conn.execute(sql.SQL("CREATE DATABASE {} TEMPLATE template0").format(sql.Identifier(name)))
    return name, url


def drop_temp_db(admin_dsn: str, name: str) -> None:
    with psycopg.connect(admin_dsn, autocommit=True) as conn:
        conn.execute(sql.SQL("DROP DATABASE IF EXISTS {} WITH (FORCE)").format(sql.Identifier(name)))


def eval_business_ranking(db_url: str, scale_rows: int) -> dict:
    fixture = json.loads(BUSINESS_FIXTURE.read_text(encoding="utf-8"))
    docs = fixture["documents"]
    queries = fixture["queries"]

    with psycopg.connect(db_url, autocommit=True) as conn:
        conn.execute("CREATE EXTENSION pg_search CASCADE")
        conn.execute("CREATE EXTENSION pg_pinyin")
        conn.execute(
            """
            CREATE TABLE eval_docs (
              id bigint PRIMARY KEY,
              title text NOT NULL,
              pinyin text NOT NULL,
              pinyin_initials text NOT NULL,
              pinyin_filtered text NOT NULL,
              pinyin_english text NOT NULL
            )
            """
        )

        rows = [(d["id"], d["title"]) for d in docs]
        # Add realistic background noise rows for latency & index-byte evaluation.
        bg_templates = [
            "华东地区供应链协同管理平台季度运行简报",
            "城市轨道交通站点客流监测与调度系统方案",
            "新能源汽车电池热管理技术规范与测试报告",
            "医疗影像智能辅助诊断算法临床验证记录",
            "分布式对象存储高可用容灾演练总结文档",
            "跨境电商保税仓清关单证审核操作手册",
            "企业级容器编排集群网络策略与安全审计",
            "智能制造产线工业物联网网关接入指南",
        ]
        next_id = max(d["id"] for d in docs) + 1
        while len(rows) < scale_rows:
            idx = len(rows) - len(docs)
            tpl = bg_templates[idx % len(bg_templates)]
            rows.append((next_id + idx, f"{tpl} 编号{idx + 1}"))

        conn.execute(
            "CREATE TEMP TABLE stage_docs (id bigint PRIMARY KEY, title text NOT NULL)"
        )
        with conn.cursor() as cur:
            with cur.copy("COPY stage_docs (id, title) FROM STDIN") as copy:
                for doc_id, title in rows:
                    copy.write_row((doc_id, title))

        t0 = time.perf_counter()
        conn.execute(
            """
            WITH numbered AS MATERIALIZED (
              SELECT id, title, (row_number() OVER (ORDER BY id) - 1) / 512 AS batch
              FROM stage_docs
            ), groups AS MATERIALIZED (
              SELECT batch,
                     array_agg(id ORDER BY id) AS ids,
                     array_agg(title ORDER BY id) AS titles
              FROM numbered GROUP BY batch
            ), conv AS MATERIALIZED (
              SELECT batch, ids, titles,
                     public.pinyin_word_romanize_batch(titles) AS py,
                     public.pinyin_initials_batch(titles) AS init,
                     public.pinyin_word_romanize_filtered_batch(titles) AS filt,
                     public.pinyin_word_romanize_english_batch(titles, true) AS eng
              FROM groups
            )
            INSERT INTO eval_docs (id, title, pinyin, pinyin_initials, pinyin_filtered, pinyin_english)
            SELECT c.ids[i], c.titles[i], c.py[i], c.init[i], c.filt[i], c.eng[i]
            FROM conv c
            CROSS JOIN LATERAL generate_subscripts(c.ids, 1) AS i
            """
        )
        batch_convert_ms = (time.perf_counter() - t0) * 1000.0

        # Build independent tables (one ParadeDB index per relation) to compare
        # exact index size, build time, and query latency cleanly.
        index_specs = {
            "default_pinyin": (
                "eval_docs_default",
                "SELECT id, title, pinyin FROM eval_docs",
                "idx_bm25_default",
                "CREATE INDEX idx_bm25_default ON eval_docs_default USING paradedb "
                "(id, (title::pdb.icu), (pinyin::pdb.whitespace))",
            ),
            "with_initials_side": (
                "eval_docs_initials",
                "SELECT id, title, pinyin, pinyin_initials FROM eval_docs",
                "idx_bm25_with_initials",
                "CREATE INDEX idx_bm25_with_initials ON eval_docs_initials USING paradedb "
                "(id, (title::pdb.icu), (pinyin::pdb.whitespace), (pinyin_initials::pdb.whitespace))",
            ),
            "filtered_optin": (
                "eval_docs_filtered",
                "SELECT id, title, pinyin_filtered FROM eval_docs",
                "idx_bm25_filtered",
                "CREATE INDEX idx_bm25_filtered ON eval_docs_filtered USING paradedb "
                "(id, (title::pdb.icu), (pinyin_filtered::pdb.whitespace))",
            ),
            "english_stemmed": (
                "eval_docs_english",
                "SELECT id, title, pinyin_english FROM eval_docs",
                "idx_bm25_english",
                "CREATE INDEX idx_bm25_english ON eval_docs_english USING paradedb "
                "(id, (title::pdb.icu), (pinyin_english::pdb.whitespace))",
            ),
        }
        index_metrics = {}
        for label, (tbl_name, select_sql, idx_name, ddl) in index_specs.items():
            conn.execute(f"CREATE TABLE {tbl_name} AS {select_sql}")
            conn.execute(f"ALTER TABLE {tbl_name} ADD PRIMARY KEY (id)")
            s = time.perf_counter()
            conn.execute(ddl)
            build_ms = (time.perf_counter() - s) * 1000.0
            conn.execute(f"ANALYZE {tbl_name}")
            size_bytes = conn.execute(
                "SELECT pg_relation_size(%s::regclass)", (idx_name,)
            ).fetchone()[0]
            index_metrics[label] = {
                "build_ms": round(build_ms, 2),
                "index_bytes": int(size_bytes),
            }

        token_stats = conn.execute(
            """
            SELECT
              sum(cardinality(string_to_array(pinyin, ' '))) AS default_tokens,
              sum(cardinality(string_to_array(pinyin_filtered, ' '))) AS filtered_tokens,
              sum(cardinality(string_to_array(pinyin_initials, ' '))) AS initials_tokens,
              sum(cardinality(string_to_array(pinyin_english, ' '))) AS english_tokens
            FROM eval_docs
            """
        ).fetchone()

        conn.execute("ANALYZE eval_docs")

        # Keep one clean search table per index to ensure pg_search selects the exact index.
        strategies = {
            "default_regex": (
                "SELECT id FROM eval_docs_default "
                "WHERE pinyin @@@ public.pinyin_regex_phrase(%s) "
                "ORDER BY pdb.score(id) DESC, id ASC LIMIT 10"
            ),
            "mode_full": (
                "SELECT id FROM eval_docs_default "
                "WHERE pinyin @@@ public.pinyin_regex_phrase_mode(%s, 'full') "
                "ORDER BY pdb.score(id) DESC, id ASC LIMIT 10"
            ),
            "native_phrase": (
                "SELECT id FROM eval_docs_default "
                "WHERE pinyin @@@ public.pinyin_phrase(%s) "
                "ORDER BY pdb.score(id) DESC, id ASC LIMIT 10"
            ),
            "mode_auto": (
                "SELECT id FROM eval_docs_default "
                "WHERE pinyin @@@ public.pinyin_regex_phrase_mode(%s, 'auto') "
                "ORDER BY pdb.score(id) DESC, id ASC LIMIT 10"
            ),
            "initials_side_field": (
                "SELECT id FROM eval_docs_initials "
                "WHERE pinyin_initials @@@ public.pinyin_initials_phrase(%s) "
                "ORDER BY pdb.score(id) DESC, id ASC LIMIT 10"
            ),
            "filtered_field_auto": (
                "SELECT id FROM eval_docs_filtered "
                "WHERE pinyin_filtered @@@ public.pinyin_regex_phrase_mode(%s, 'auto') "
                "ORDER BY pdb.score(id) DESC, id ASC LIMIT 10"
            ),
            "english_stemmed_phrase": (
                "SELECT id FROM eval_docs_english "
                "WHERE pinyin_english @@@ ("
                "  SELECT CASE WHEN cardinality(toks) > 1 "
                "    THEN pdb.phrase(toks, 0) ELSE pdb.term(toks[1]) END "
                "  FROM (SELECT string_to_array(public.pinyin_word_romanize_english(%s, true), ' ') AS toks) s"
                ") "
                "ORDER BY pdb.score(id) DESC, id ASC LIMIT 10"
            ),
        }

        # Warm up query plans once.
        for q_sql in strategies.values():
            conn.execute(q_sql, ("zhongguo",)).fetchall()

        results_by_strategy = {}
        for strat_name, q_sql in strategies.items():
            all_hits = []
            by_kind: dict[str, list] = {}
            for q in queries:
                rel_map = {int(k): int(v) for k, v in q["relevance"].items()}
                t_q = time.perf_counter()
                hit_ids = [r[0] for r in conn.execute(q_sql, (q["query"],)).fetchall()]
                lat_ms = (time.perf_counter() - t_q) * 1000.0
                entry = (rel_map, hit_ids, lat_ms)
                all_hits.append(entry)
                by_kind.setdefault(q["kind"], []).append(entry)

            results_by_strategy[strat_name] = {
                "overall": compute_ir_metrics(all_hits),
                "by_kind": {k: compute_ir_metrics(v) for k, v in sorted(by_kind.items())},
            }

    return {
        "scale_rows": scale_rows,
        "batch_convert_all4_ms": round(batch_convert_ms, 2),
        "token_counts": {
            "default": int(token_stats[0]),
            "filtered": int(token_stats[1]),
            "initials": int(token_stats[2]),
            "english": int(token_stats[3]),
            "filtered_reduction_pct": round(
                (1.0 - token_stats[1] / token_stats[0]) * 100.0, 3
            )
            if token_stats[0]
            else 0.0,
        },
        "indexes": index_metrics,
        "strategies": results_by_strategy,
    }


def eval_polyphone_domain(db_url: str) -> dict:
    cases = json.loads(POLYPHONE_FIXTURE.read_text(encoding="utf-8"))
    with psycopg.connect(db_url, autocommit=True) as conn:
        conn.execute("CREATE EXTENSION IF NOT EXISTS pg_search CASCADE")
        conn.execute("CREATE EXTENSION IF NOT EXISTS pg_pinyin")
        conn.execute(
            "CREATE TABLE poly_eval (id integer PRIMARY KEY, text text NOT NULL, "
            "pinyin text GENERATED ALWAYS AS (public.pinyin_word_romanize(text)) STORED)"
        )
        for idx, case in enumerate(cases, start=1):
            conn.execute("INSERT INTO poly_eval (id, text) VALUES (%s, %s)", (idx, case["text"]))
        conn.execute(
            "CREATE INDEX poly_eval_bm25 ON poly_eval USING paradedb (id, (pinyin::pdb.whitespace))"
        )

        exact_matches = 0
        retrieval_hits = 0
        mismatches = []
        for idx, case in enumerate(cases, start=1):
            got = conn.execute(
                "SELECT pinyin FROM poly_eval WHERE id = %s", (idx,)
            ).fetchone()[0]
            if got == case["expected"]:
                exact_matches += 1
            else:
                mismatches.append({"text": case["text"], "expected": case["expected"], "got": got})
            hits = [
                r[0]
                for r in conn.execute(
                    "SELECT id FROM poly_eval WHERE pinyin @@@ public.pinyin_regex_phrase_mode(%s, 'auto', 2)",
                    (case["query"],),
                ).fetchall()
            ]
            if idx in hits:
                retrieval_hits += 1
    return {
        "total_cases": len(cases),
        "exact_reading_matches": exact_matches,
        "exact_reading_accuracy": round(exact_matches / len(cases), 4),
        "bm25_retrieval_hits": retrieval_hits,
        "bm25_retrieval_rate": round(retrieval_hits / len(cases), 4),
        "mismatches": mismatches,
    }


def eval_frozen_vs_live_backend(db_url: str, rows: int, rounds: int) -> dict:
    results = {}
    for mode in ("frozen", "live_spi"):
        with psycopg.connect(db_url, autocommit=True) as setup_conn:
            setup_conn.execute("CREATE EXTENSION IF NOT EXISTS pg_pinyin")
            if mode == "frozen":
                setup_conn.execute("SELECT * FROM public.pinyin_upgrade_dictionary('reset')")
            else:
                setup_conn.execute(
                    "UPDATE pinyin.pinyin_dictionary_meta SET dirty = true WHERE singleton"
                )
            frozen_active = setup_conn.execute(
                "SELECT frozen_active FROM public.pinyin_dictionary_status()"
            ).fetchone()[0]

        cold_samples = []
        rss_samples_kib = []
        for _ in range(rounds):
            with psycopg.connect(db_url, autocommit=True) as conn:
                pid = conn.execute("SELECT pg_backend_pid()").fetchone()[0]
                t0 = time.perf_counter()
                val = conn.execute(
                    "SELECT public.pinyin_word_romanize('中国银行股份有限公司北京分行')"
                ).fetchone()[0]
                cold_ms = (time.perf_counter() - t0) * 1000.0
                assert val == "zhong guo yin hang gu fen you xian gong si bei jing fen hang"
                cold_samples.append(cold_ms)
                rss = read_proc_rss_kib(pid)
                if rss is not None:
                    rss_samples_kib.append(rss)

        warm_scalar_samples = []
        warm_batch_samples = []
        with psycopg.connect(db_url, autocommit=True) as conn:
            conn.execute(
                "CREATE TEMP TABLE bench_in AS "
                "SELECT i, ('中国银行股份有限公司北京分行 东莞市莞城街道 ' || i)::text AS doc "
                "FROM generate_series(1, %s) i",
                (rows,),
            )
            # Warm up once
            conn.execute("SELECT public.pinyin_word_romanize('中国银行')").fetchone()
            for _ in range(rounds):
                t0 = time.perf_counter()
                conn.execute(
                    "SELECT sum(octet_length(public.pinyin_word_romanize(doc))) FROM bench_in"
                ).fetchone()
                warm_scalar_samples.append((time.perf_counter() - t0) * 1000.0)

                t1 = time.perf_counter()
                conn.execute(
                    """
                    WITH g AS (
                      SELECT (i - 1) / 512 AS b, array_agg(doc ORDER BY i) AS arr
                      FROM bench_in GROUP BY 1
                    )
                    SELECT sum(octet_length(u))
                    FROM g, LATERAL unnest(public.pinyin_word_romanize_batch(arr)) AS u
                    """
                ).fetchone()
                warm_batch_samples.append((time.perf_counter() - t1) * 1000.0)

        results[mode] = {
            "frozen_active": bool(frozen_active),
            "cold_first_query_median_ms": round(statistics.median(cold_samples), 3),
            "cold_first_query_min_ms": round(min(cold_samples), 3),
            "backend_rss_median_mib": round(statistics.median(rss_samples_kib) / 1024.0, 2)
            if rss_samples_kib
            else None,
            "warm_scalar_20k_median_ms": round(statistics.median(warm_scalar_samples), 2),
            "warm_batch512_20k_median_ms": round(statistics.median(warm_batch_samples), 2),
        }
    return results


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dsn", default=os.environ.get("PGURL", "postgres://postgres@127.0.0.1:5432/postgres"))
    parser.add_argument("--rows", type=int, default=20000)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--output", type=Path, default=Path("/tmp/pg-pinyin-roadmap-bench"))
    args = parser.parse_args()

    args.output.mkdir(parents=True, exist_ok=True)

    with psycopg.connect(args.dsn, autocommit=True) as conn:
        pg_version = conn.execute("SELECT version()").fetchone()[0]
        pg_search_version = conn.execute(
            "SELECT default_version FROM pg_available_extensions WHERE name = 'pg_search'"
        ).fetchone()[0]
        pg_pinyin_version = conn.execute(
            "SELECT default_version FROM pg_available_extensions WHERE name = 'pg_pinyin'"
        ).fetchone()[0]

    db_name, db_url = create_temp_db(args.dsn, "pinyin_roadmap_bench")
    try:
        business = eval_business_ranking(db_url, args.rows)
        polyphone = eval_polyphone_domain(db_url)
        frozen_vs_live = eval_frozen_vs_live_backend(db_url, args.rows, args.rounds)
    finally:
        drop_temp_db(args.dsn, db_name)

    report = {
        "environment": {
            "pg_version": pg_version,
            "pg_search_version": pg_search_version,
            "pg_pinyin_version": pg_pinyin_version,
            "rows": args.rows,
            "rounds": args.rounds,
        },
        "business_ranking": business,
        "polyphone_domain": polyphone,
        "frozen_vs_live_backend": frozen_vs_live,
    }

    json_path = args.output / "roadmap_benchmark_pg19.json"
    json_path.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2, ensure_ascii=False))
    print(f"\nSaved full benchmark report to {json_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
