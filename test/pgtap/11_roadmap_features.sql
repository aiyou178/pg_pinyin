BEGIN;

CREATE EXTENSION IF NOT EXISTS pgtap;
CREATE EXTENSION IF NOT EXISTS pg_pinyin;

SELECT no_plan();

-- 1. Frozen fast path, status inspection, DML fallback, and rollback restoration.
SELECT is(
  (SELECT frozen_active FROM public.pinyin_dictionary_status()),
  true,
  'fresh extension starts on embedded frozen fast path'
);
SELECT is(
  (SELECT is_modified FROM public.pinyin_dictionary_status()),
  false,
  'fresh extension reports unmodified base dictionary'
);
SELECT ok(
  (SELECT length(embedded_digest) = 64 AND embedded_digest = installed_digest
   FROM public.pinyin_dictionary_status()),
  'embedded digest is recorded as 64-char sha256 hex'
);

-- Curated polyphone & domain readings (Candidate 4).
SELECT is(
  public.pinyin_word_romanize('广东省东莞市莞城街道'),
  'guang dong sheng dong guan shi guan cheng jie dao',
  'curated place polyphone: 莞城'
);
SELECT is(
  public.pinyin_word_romanize('山西运城解州关帝庙'),
  'shan xi yun cheng xie zhou guan di miao',
  'curated place polyphone: 解州'
);
SELECT is(
  public.pinyin_word_romanize('山东省德州市乐陵市'),
  'shan dong sheng de zhou shi la ling shi',
  'curated place polyphone: 乐陵'
);
SELECT is(
  public.pinyin_word_romanize('单田芳查良镛任正非'),
  'shan tian fang zha liang yong ren zheng fei',
  'curated person polyphones'
);
SELECT is(
  public.pinyin_word_romanize('网关集群负载均衡与回调通知及下载量'),
  'wang guan ji qun fu zai jun heng yu hui diao tong zhi ji xia zai liang',
  'curated domain technical polyphones'
);

-- Trigger marks dirty and switches off frozen fast path; rollback restores it.
SAVEPOINT frozen_dml_probe;
INSERT INTO pinyin.pinyin_words(word, pinyin) VALUES ('冻结探针', 'dong jie tan zhen');
SELECT is(
  (SELECT frozen_active FROM public.pinyin_dictionary_status()),
  false,
  'DML on base table switches off frozen fast path'
);
SELECT is(
  public.pinyin_word_romanize('冻结探针'),
  'dong jie tan zhen',
  'live SPI fallback serves newly inserted word immediately'
);
ROLLBACK TO SAVEPOINT frozen_dml_probe;

SELECT is(
  (SELECT frozen_active FROM public.pinyin_dictionary_status()),
  true,
  'savepoint rollback restores frozen fast path'
);

-- 2. English stemming, diacritic/fullwidth folding, and possessives (Roadmap Item 4).
SELECT is(public.pinyin_english_stem('Running'), 'run', 'porter2 stem running -> run');
SELECT is(public.pinyin_english_stem('Databases'), 'databas', 'porter2 stem databases -> databas');
SELECT is(public.pinyin_english_stem('User''s'), 'user', 'possessive stripped before stemming');
SELECT is(
  public.pinyin_english_normalize('PostgreSQL’s Café naïve résumé ＡＢＣ123 running!', true),
  'postgresql cafe naiv resum abc123 run',
  'english normalize with stemming folds accents, fullwidth, and possessives'
);
SELECT is(
  public.pinyin_english_normalize('PostgreSQL’s Café naïve résumé ＡＢＣ123 running!', false),
  'postgresql cafe naive resume abc123 running',
  'english normalize without stemming preserves unstemmed folded words'
);
SELECT is(
  public.pinyin_word_romanize_english('上海 Café 的 running databases 指南', true),
  'shang hai cafe de run databas zhi nan',
  'mixed Chinese + English stemming romanization'
);
SELECT is(
  public.pinyin_word_romanize_english_batch(ARRAY['PostgreSQL''s running', NULL, '重庆 Café'], true),
  ARRAY['postgresql run', NULL, 'chong qing cafe']::text[],
  'english batch preserves NULL elements'
);
SELECT is(
  public.pinyin_english_normalize(
    'Cafe' || chr(769) || '''s re' || chr(769) || 'sume' || chr(769) || 's İstanbul ıstanbul',
    true
  ),
  'cafe resum istanbul istanbul',
  'english normalize handles NFD combining diacritics and Turkish dotted/dotless I'
);
SELECT is(
  public.pinyin_word_romanize_english(
    '上海 Cafe' || chr(769) || '''s re' || chr(769) || 'sume' || chr(769) || 's',
    true
  ),
  'shang hai cafe resum',
  'mixed Chinese + NFD English romanization keeps NFD words intact'
);

-- 3. Positional initials side field (Candidate 2).
SELECT is(
  public.pinyin_initials('中国银行北京分行'),
  'z g y h b j f h',
  'polyphone-aware positional initials for 中国银行北京分行'
);
SELECT is(
  public.pinyin_initials('重庆解放碑 PostgreSQL'),
  'c q j f b p',
  'positional initials handles mixed Chinese and ASCII token'
);
SELECT is(
  public.pinyin_initials_batch(ARRAY['单田芳', NULL, '东莞市莞城']),
  ARRAY['s t f', NULL, 'd g s g c']::text[],
  'initials batch preserves NULL elements'
);
SELECT is(
  public.pinyin_initials_query_tokens('ZGYH'),
  ARRAY['z', 'g', 'y', 'h']::text[],
  'initials query tokens splits ASCII initials'
);
SELECT is(
  public.pinyin_initials_query_tokens('中国银行'),
  ARRAY['z', 'g', 'y', 'h']::text[],
  'initials query tokens romanizes Han input into positional initials'
);
SELECT is(
  public.pinyin_initials('二〇〇八'),
  'e l l b',
  'initials maps non-Han dictionary char 〇 consistently'
);
SELECT is(
  public.pinyin_initials_query_tokens('二〇〇八'),
  ARRAY['e', 'l', 'l', 'b']::text[],
  'initials query tokens matches pinyin_initials for 〇'
);

-- Suffix overlay changes initials when reading changes.
CREATE TABLE pinyin.pinyin_words_init_probe (
  word text PRIMARY KEY,
  pinyin text NOT NULL
);
INSERT INTO pinyin.pinyin_words_init_probe VALUES
  ('银行', 'yin hang'),
  ('重庆', 'zhong qing');
SELECT is(
  public.pinyin_initials('重庆银行', 'init_probe'),
  'z q y h',
  'initials honors suffix word overlay'
);

-- 4. Suffix status and reconciliation (Roadmap Item 3).
SELECT results_eq(
  $$SELECT suffix, table_name, kind, total_rows, redundant_rows, override_rows
    FROM public.pinyin_suffix_dictionary_status('init_probe')$$,
  $$VALUES ('init_probe'::text, 'pinyin_words_init_probe'::text, 'words'::text, 2::bigint, 1::bigint, 1::bigint)$$,
  'suffix dictionary status identifies redundant vs override rows'
);
SELECT results_eq(
  $$SELECT table_name, total_rows, redundant_rows, override_rows, pruned_rows
    FROM public.pinyin_reconcile_suffix_dictionary('init_probe', false)$$,
  $$VALUES ('pinyin_words_init_probe'::text, 2::bigint, 1::bigint, 1::bigint, 0::bigint)$$,
  'reconcile dry-run reports redundant count without deleting'
);
SELECT results_eq(
  $$SELECT table_name, total_rows, redundant_rows, override_rows, pruned_rows
    FROM public.pinyin_reconcile_suffix_dictionary('init_probe', true)$$,
  $$VALUES ('pinyin_words_init_probe'::text, 2::bigint, 1::bigint, 1::bigint, 1::bigint)$$,
  'reconcile prune removes redundant row and keeps override'
);
SELECT is(
  (SELECT count(*) FROM pinyin.pinyin_words_init_probe),
  1::bigint,
  'only override row remains after prune'
);
SELECT is(
  public.pinyin_initials('重庆银行', 'init_probe'),
  'z q y h',
  'override remains active after prune'
);

-- Duplicate-key PK-less suffix table: pruning deletes only redundant (key, pinyin) rows.
CREATE TABLE pinyin.pinyin_words_dup_probe (
  word text NOT NULL,
  pinyin text NOT NULL
);
INSERT INTO pinyin.pinyin_words_dup_probe VALUES
  ('银行', 'yin hang'),
  ('银行', 'yin xing override'),
  ('银行', 'yin hang');
SELECT results_eq(
  $$SELECT table_name, total_rows, redundant_rows, override_rows, pruned_rows
    FROM public.pinyin_reconcile_suffix_dictionary('dup_probe', true)$$,
  $$VALUES ('pinyin_words_dup_probe'::text, 3::bigint, 2::bigint, 1::bigint, 2::bigint)$$,
  'duplicate-key suffix prune removes only redundant pairs and counts exact deletions'
);
SELECT is(
  (SELECT pinyin FROM pinyin.pinyin_words_dup_probe),
  'yin xing override',
  'duplicate-key suffix prune preserves override row sharing the same key'
);

-- 5. Smooth base dictionary upgrade strategies (merge, sync, reset).
SAVEPOINT upgrade_strategy_probe;
INSERT INTO pinyin.pinyin_words(word, pinyin) VALUES ('自定义词条', 'zi ding yi ci tiao');
UPDATE pinyin.pinyin_words SET pinyin = 'le ling custom' WHERE word = '乐陵';
DELETE FROM pinyin.pinyin_words WHERE word = '莞城';

SELECT is(
  (SELECT inserted_rows FROM public.pinyin_upgrade_dictionary('merge') WHERE table_name = 'pinyin_words'),
  1::bigint,
  'merge re-inserts missing base word'
);
SELECT is(
  public.pinyin_word_romanize('莞城'),
  'guan cheng',
  'merged word is immediately visible'
);
SELECT is(
  public.pinyin_word_romanize('乐陵'),
  'le ling custom',
  'merge preserves modified base reading'
);
SELECT is(
  public.pinyin_word_romanize('自定义词条'),
  'zi ding yi ci tiao',
  'merge preserves custom extra word'
);
SELECT is(
  (SELECT frozen_active FROM public.pinyin_dictionary_status()),
  false,
  'merge keeps frozen_active false when custom edits remain'
);

SELECT is(
  (SELECT updated_rows FROM public.pinyin_upgrade_dictionary('sync') WHERE table_name = 'pinyin_words'),
  1::bigint,
  'sync updates modified base row back to embedded reading'
);
SELECT is(
  public.pinyin_word_romanize('乐陵'),
  'la ling',
  'sync restores curated base reading'
);
SELECT is(
  public.pinyin_word_romanize('自定义词条'),
  'zi ding yi ci tiao',
  'sync still preserves custom extra word'
);

SELECT is(
  (SELECT deleted_rows FROM public.pinyin_upgrade_dictionary('reset') WHERE table_name = 'pinyin_words'),
  1::bigint,
  'reset deletes extra custom row'
);
SELECT is(
  (SELECT frozen_active FROM public.pinyin_dictionary_status()),
  true,
  'reset reactivates embedded frozen fast path'
);
SELECT throws_ok(
  $$SELECT * FROM public.pinyin_upgrade_dictionary('bogus')$$,
  '22023',
  NULL,
  'invalid upgrade strategy fails with invalid_parameter_value'
);
ROLLBACK TO SAVEPOINT upgrade_strategy_probe;

-- 6. Opt-in entity/POS-protected conservative filtered pinyin (Candidate 5).
SELECT is(
  public.pinyin_word_romanize_filtered('中国银行的信用卡业务'),
  'zhong guo yin hang xin yong ka ye wu',
  'filtered mode drops standalone structural particle in longer text'
);
SELECT is(
  public.pinyin_word_romanize_filtered('好的'),
  'hao de',
  'filtered mode protects short inputs (<= 4 tokens)'
);
SELECT is(
  public.pinyin_word_romanize_filtered('目的明确且不了解细节的方案'),
  'mu di ming que qie bu liao jie xi jie fang an',
  'filtered mode preserves 目的, 不, 了解 while dropping standalone 的'
);
SELECT is(
  public.pinyin_word_romanize('中国银行的信用卡业务'),
  'zhong guo yin hang de xin yong ka ye wu',
  'default pinyin_word_romanize remains unchanged'
);
SELECT is(
  public.pinyin_word_romanize_filtered_batch(ARRAY['好的', NULL, '中国银行的信用卡业务']),
  ARRAY['hao de', NULL, 'zhong guo yin hang xin yong ka ye wu']::text[],
  'filtered batch preserves NULL elements'
);

-- 7. Conditional pg_search BM25 check for pinyin_initials_phrase.
DO $initials_bm25$
BEGIN
  IF to_regtype('pdb.query') IS NOT NULL THEN
    CREATE TEMP TABLE initials_bm25_probe (
      id integer PRIMARY KEY,
      title text NOT NULL,
      initials text GENERATED ALWAYS AS (public.pinyin_initials(title)) STORED
    );
    INSERT INTO initials_bm25_probe (id, title) VALUES
      (1, '中国银行股份有限公司北京分行'),
      (2, '武汉市中心医院后湖院区'),
      (3, '招商银行深圳分行');
    CREATE INDEX initials_bm25_probe_idx ON initials_bm25_probe
      USING paradedb (id, (initials::pdb.whitespace));
  END IF;
END;
$initials_bm25$;

SELECT CASE
  WHEN to_regtype('pdb.query') IS NOT NULL THEN
    is(
      (SELECT array_agg(id ORDER BY id) FROM initials_bm25_probe WHERE initials @@@ public.pinyin_initials_phrase('zgyh')),
      ARRAY[1]::integer[],
      'pinyin_initials_phrase matches positional initials on BM25 index'
    )
  ELSE
    skip('pg_search not installed in pgTAP database', 1)
END;

SELECT CASE
  WHEN to_regtype('pdb.query') IS NOT NULL THEN
    throws_ok(
      $$SELECT public.pinyin_initials_phrase('zgyh', -1)$$,
      '22023',
      'pinyin initials phrase slope must be non-negative',
      'pinyin_initials_phrase rejects negative slope'
    )
  ELSE
    skip('pg_search not installed in pgTAP database', 1)
END;

SELECT * FROM finish();

ROLLBACK;
