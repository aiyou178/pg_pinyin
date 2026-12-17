-- Standalone example: Fuzzy pinyin & typo-tolerant search using pg_trgm (no pg_search).
-- Run with: psql "$PGURL" -v ON_ERROR_STOP=1 -f examples/02_pg_trgm_fuzzy_search.sql

BEGIN;

CREATE EXTENSION IF NOT EXISTS pg_pinyin;
CREATE EXTENSION IF NOT EXISTS pg_trgm;

CREATE TEMP TABLE places (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  name text NOT NULL,
  pinyin text GENERATED ALWAYS AS (public.pinyin_word_romanize(name)) STORED,
  initials text GENERATED ALWAYS AS (replace(public.pinyin_initials(name), ' ', '')) STORED
);

CREATE INDEX places_pinyin_trgm_idx ON places USING gin (pinyin gin_trgm_ops);
CREATE INDEX places_initials_trgm_idx ON places USING gin (initials gin_trgm_ops);

INSERT INTO places (name) VALUES
  ('西安天安门广场'),
  ('山西运城解州关帝庙'),
  ('山东省乐陵市'),
  ('安徽省六安市'),
  ('广州市番禺区长隆'),
  ('吕梁市绿色旅游景区'),
  ('杭州西湖灵隐寺');

ANALYZE places;

-- 1. Substring pinyin match with ILIKE accelerated by GIN trigram index.
SELECT id, name, pinyin
FROM places
WHERE pinyin ILIKE '%xie zhou%'
ORDER BY id;

-- 2. Typo-tolerant similarity ranking (e.g. "lv liang lv you").
SELECT id, name, pinyin, round(word_similarity('lv liang lv you', pinyin)::numeric, 3) AS score
FROM places
WHERE 'lv liang lv you' <% pinyin
ORDER BY score DESC, id;

-- 3. Initials substring search.
SELECT id, name, initials
FROM places
WHERE initials LIKE '%gzspy%'
ORDER BY id;

ROLLBACK;
