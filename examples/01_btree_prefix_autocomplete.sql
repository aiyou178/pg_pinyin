-- Standalone example: B-tree prefix & initials autocomplete without pg_search.
-- Run with: psql "$PGURL" -v ON_ERROR_STOP=1 -f examples/01_btree_prefix_autocomplete.sql

BEGIN;

CREATE EXTENSION IF NOT EXISTS pg_pinyin;

CREATE TEMP TABLE contacts (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  full_name text NOT NULL,
  pinyin text GENERATED ALWAYS AS (public.pinyin_word_romanize(full_name)) STORED,
  pinyin_compact text GENERATED ALWAYS AS (replace(public.pinyin_word_romanize(full_name), ' ', '')) STORED,
  initials text GENERATED ALWAYS AS (replace(public.pinyin_initials(full_name), ' ', '')) STORED
);

CREATE INDEX contacts_pinyin_prefix_idx ON contacts (pinyin_compact text_pattern_ops);
CREATE INDEX contacts_initials_prefix_idx ON contacts (initials text_pattern_ops);

INSERT INTO contacts (full_name) VALUES
  ('中国银行北京分行'),
  ('招商银行深圳分行'),
  ('武汉市中心医院'),
  ('重庆解放碑火锅'),
  ('东莞市莞城街道'),
  ('任正非'),
  ('单田芳'),
  ('查良镛');

ANALYZE contacts;

-- 1. Prefix autocomplete on full pinyin (uses B-tree text_pattern_ops).
SELECT id, full_name, pinyin
FROM contacts
WHERE pinyin_compact LIKE 'zhongguoyinhang%'
ORDER BY id;

-- 2. Instant initials autocomplete (polyphone-accurate: zgyh, whszxyy, stf, rzf).
SELECT id, full_name, initials
FROM contacts
WHERE initials LIKE 'zgyh%'
ORDER BY id;

SELECT id, full_name, initials
FROM contacts
WHERE initials LIKE 'stf%'
ORDER BY id;

ROLLBACK;
