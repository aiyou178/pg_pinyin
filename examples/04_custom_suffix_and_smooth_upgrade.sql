-- Standalone example: User suffix dictionaries and smooth in-DB upgrades.
-- Run with: psql "$PGURL" -v ON_ERROR_STOP=1 -f examples/04_custom_suffix_and_smooth_upgrade.sql

BEGIN;

CREATE EXTENSION IF NOT EXISTS pg_pinyin;

-- 1. Inspect current base dictionary state (including frozen fast-path status).
SELECT embedded_digest, installed_digest, is_modified, frozen_active,
       mapping_count, words_count, token_count
FROM public.pinyin_dictionary_status();

-- 2. Create a business-specific suffix overlay without mutating base tables.
CREATE TABLE pinyin.pinyin_words_demo_biz (
  word text PRIMARY KEY,
  pinyin text NOT NULL
);
INSERT INTO pinyin.pinyin_words_demo_biz (word, pinyin) VALUES
  ('银行', 'yin hang'),
  ('重庆', 'chong qing'),
  ('内部代号', 'nei bu dai hao');

SELECT public.pinyin_word_romanize('内部代号银行', 'demo_biz') AS with_suffix;

-- 3. Audit suffix dictionaries for redundant rows after an extension upgrade.
SELECT suffix, table_name, kind, total_rows, redundant_rows, override_rows
FROM public.pinyin_suffix_dictionary_status('demo_biz');

-- 4. Dry-run reconciliation first, then prune redundant rows while keeping overrides.
SELECT * FROM public.pinyin_reconcile_suffix_dictionary('demo_biz', false);
SELECT * FROM public.pinyin_reconcile_suffix_dictionary('demo_biz', true);

-- 5. Transactional base dictionary merge (adds missing extension entries while
--    preserving any custom base-table edits).
SELECT * FROM public.pinyin_upgrade_dictionary('merge');

ROLLBACK;
