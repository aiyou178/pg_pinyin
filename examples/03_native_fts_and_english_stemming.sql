-- Standalone example: Native PostgreSQL FTS (tsvector/tsquery) with mixed
-- Chinese pinyin, English stemming, and opt-in entity-protected filtering.
-- Run with: psql "$PGURL" -v ON_ERROR_STOP=1 -f examples/03_native_fts_and_english_stemming.sql

BEGIN;

CREATE EXTENSION IF NOT EXISTS pg_pinyin;

CREATE TEMP TABLE docs (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  title text NOT NULL,
  pinyin_en text GENERATED ALWAYS AS (public.pinyin_word_romanize_english(title, true)) STORED,
  pinyin_filtered text GENERATED ALWAYS AS (public.pinyin_word_romanize_filtered(title)) STORED,
  tsv tsvector GENERATED ALWAYS AS (
    to_tsvector('simple', public.pinyin_word_romanize_english(title, true))
  ) STORED
);

CREATE INDEX docs_tsv_gin_idx ON docs USING gin (tsv);

INSERT INTO docs (title) VALUES
  ('PostgreSQL’s Café 数据库搜索与 running databases 指南'),
  ('中国银行的信用卡业务办理指南'),
  ('高并发系统的负载均衡与回调函数下载量统计'),
  ('目的明确不了解的方案设计');

ANALYZE docs;

-- 1. Inflected + accented English + Chinese query matches via Porter2 stemming.
WITH q AS (
  SELECT plainto_tsquery(
    'simple',
    public.pinyin_word_romanize_english('PostgreSQL café database run', true)
  ) AS query
)
SELECT d.id, d.title, d.pinyin_en, round(ts_rank(d.tsv, q.query)::numeric, 4) AS rank
FROM docs d, q
WHERE d.tsv @@ q.query
ORDER BY rank DESC, d.id;

-- 2. Phrase search on native tsvector using phraseto_tsquery.
SELECT id, title, pinyin_filtered
FROM docs
WHERE tsv @@ phraseto_tsquery('simple', 'fu zai jun heng')
ORDER BY id;

-- 3. Inspect opt-in entity-protected filtered pinyin:
--    standalone '的' is removed while '目的' / '了解' / '不' are protected.
SELECT id, title, pinyin_filtered
FROM docs
ORDER BY id;

ROLLBACK;
