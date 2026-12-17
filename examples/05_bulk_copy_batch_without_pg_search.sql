-- Standalone example: Batch ingestion without pg_search using staged arrays
-- and native PostgreSQL indexes.
-- Run with: psql "$PGURL" -v ON_ERROR_STOP=1 -f examples/05_bulk_copy_batch_without_pg_search.sql

BEGIN;

CREATE EXTENSION IF NOT EXISTS pg_pinyin;

CREATE TEMP TABLE articles (
  id bigint PRIMARY KEY,
  title text,
  pinyin text,
  initials text,
  pinyin_en text
);

CREATE TEMP TABLE import_stage (
  id bigint PRIMARY KEY,
  title text
) ON COMMIT DELETE ROWS;

INSERT INTO import_stage (id, title) VALUES
  (1, '中国银行信用卡申请'),
  (2, 'PostgreSQL 19 数据库行锁与并发控制'),
  (3, NULL),
  (4, ''),
  (5, '东莞市莞城街道办事处');

WITH numbered AS MATERIALIZED (
  SELECT id, title, (row_number() OVER (ORDER BY id) - 1) / 512 AS batch
  FROM import_stage
), groups AS MATERIALIZED (
  SELECT batch,
         array_agg(id ORDER BY id) AS ids,
         array_agg(title ORDER BY id) AS titles
  FROM numbered
  GROUP BY batch
), converted AS MATERIALIZED (
  SELECT batch,
         ids,
         titles,
         public.pinyin_word_romanize_batch(titles) AS pinyins,
         public.pinyin_initials_batch(titles) AS initialss,
         public.pinyin_word_romanize_english_batch(titles, true) AS pinyin_ens
  FROM groups
)
INSERT INTO articles (id, title, pinyin, initials, pinyin_en)
SELECT c.ids[idx],
       c.titles[idx],
       c.pinyins[idx],
       c.initialss[idx],
       c.pinyin_ens[idx]
FROM converted c
CROSS JOIN LATERAL generate_subscripts(c.ids, 1) AS idx
ORDER BY c.batch, idx;

CREATE INDEX articles_tsv_idx ON articles USING gin (to_tsvector('simple', coalesce(pinyin_en, '')));
CREATE INDEX articles_initials_idx ON articles ((replace(coalesce(initials, ''), ' ', '')) text_pattern_ops);
ANALYZE articles;

SELECT id, title, pinyin, initials, pinyin_en
FROM articles
ORDER BY id;

ROLLBACK;
