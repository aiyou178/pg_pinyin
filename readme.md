<p align="center">
  <img src="assets/logo/pg-pinyin-512.png" alt="pg_pinyin logo" width="160" height="160">
</p>

# pg_pinyin

[中文说明](README.zh-CN.md) | [Logo](assets/logo)

`pg_pinyin` is a PostgreSQL extension for Chinese pinyin romanization and pinyin search. It ships two options:

- **Rust extension (recommended)**: built-in syllable-preserving dictionaries with a zero-copy frozen fast path, full/prefix/initials romanization, English normalization & Porter2 stemming, opt-in conservative entity-protected filtering, batch APIs, optional `pg_search` query helpers, and live customizable dictionaries.
- **Pure SQL baseline (`sql/pinyin.sql`)**: standalone SQL romanization without native extension dependencies.

## Compatibility

| Component | Supported Versions |
| --- | --- |
| PostgreSQL | 15 (`15.20+`), 16 (`16.16+`), 17 (`17.12+`), 18 (`18.7+`), 19 (`19.0+`) |
| `pg_search` (optional) | `0.28.1` (extension also runs standalone without `pg_search`) |

## Installation & Upgrade

To enable `pg_search` query helpers, create `pg_search` **before** `pg_pinyin` in the target database:

```sql
-- Optional: ParadeDB BM25 integration
CREATE EXTENSION IF NOT EXISTS pg_search CASCADE;

CREATE EXTENSION IF NOT EXISTS pg_pinyin;
```

Upgrading an existing database to `0.0.11` preserves all legacy function OIDs, generated columns, and custom dictionary rows:

```sql
ALTER EXTENSION pg_pinyin UPDATE TO '0.0.11';

-- Inspect dictionary and frozen fast-path status
SELECT * FROM public.pinyin_dictionary_status();

-- Reconcile bundled dictionary entries on demand:
-- 'merge': insert missing bundled rows while preserving all local edits
-- 'sync' : update bundled rows to new readings while preserving custom extra rows
-- 'reset': restore exact bundled baseline and enable the zero-copy frozen fast path
SELECT * FROM public.pinyin_upgrade_dictionary('merge');
```

## SQL API Reference

### 1. Core Romanization & Batch Conversion

- `pinyin_char_romanize(origin text [, suffix text]) -> text`: character-level romanization.
- `pinyin_word_romanize(origin text [, suffix text]) -> text`: longest-match phrase romanization preserving polyphone readings and syllable boundaries.
- `pinyin_word_romanize(tokenizer_input anyelement [, suffix text]) -> text`: accepts `text[]` or `pdb` tokenizer outputs (such as `name::pdb.icu`).
- `pinyin_word_romanize_batch(origins text[] [, suffix text]) -> text[]`: converts a batch of documents in one call while preserving `NULL` elements.

### 2. English Normalization & Stemming (For Standalone PostgreSQL)

> When using `pg_search`, configure `pg_search`'s native `title::pdb.icu('stemmer=english', 'ascii_folding=true')` on the **original text column** and keep `pinyin::pdb.whitespace` on the pinyin column (`pg_pinyin`'s query helpers emit raw `pdb.term` / `pdb.phrase_array` / `pdb.regex_phrase` queries that bypass column tokenizers). The helpers below are intended for **standalone PostgreSQL without `pg_search`** (e.g., `to_tsvector('simple', ...)`, B-tree, or `pg_trgm`, avoiding `to_tsvector('english', ...)` stopword removal on pinyin syllables such as `a`, `an`, `he`, `me`, `she`).

- `pinyin_english_stem(word text) -> text`: Porter2/Snowball English stemmer with possessive (`'s` / `’s`) and diacritic folding.
- `pinyin_english_normalize(value text, stem bool DEFAULT true) -> text`: folds diacritics, fullwidth Latin/digits, ligatures, possessives, and optionally stems English tokens.
- `pinyin_word_romanize_english(origin text [, suffix text], stem bool DEFAULT true) -> text`: mixed Chinese pinyin + normalized/stemmed English.
- `pinyin_word_romanize_english_batch(origins text[] [, suffix text], stem bool DEFAULT true) -> text[]`: batch mixed Chinese + English conversion.

### 3. Opt-In Positional Initials

- `pinyin_initials(origin text [, suffix text]) -> text`: space-separated polyphone-accurate positional initials (e.g. `中国银行 -> z g y h`).
- `pinyin_initials_batch(origins text[] [, suffix text]) -> text[]`: batch positional initials.
- `pinyin_initials_query_tokens(value text) -> text[]`: parses ASCII/fullwidth initials or Han input into positional single-character tokens.
- `pinyin_initials_phrase(value text, slope integer DEFAULT NULL) -> pdb.query`: native positional phrase query for initials fields (requires `pg_search`).

### 4. Opt-In Entity-Protected Filtered Pinyin

- `pinyin_word_romanize_filtered(origin text [, suffix text]) -> text`: protects short inputs (`<= 4` tokens), multi-character phrases, entities, and negation while dropping standalone structural/modal particles (`的`, `了`, `呢`, `吧`, etc.) in longer spans; leaves default `pinyin_word_romanize` untouched.
- `pinyin_word_romanize_filtered_batch(origins text[] [, suffix text]) -> text[]`: batch filtered romanization.

### 5. Optional `pg_search` Query Helpers

Installed when `pg_search` is enabled before `pg_pinyin`:

- `pinyin_regex_phrase(value text, slope int DEFAULT NULL, max_expansions int DEFAULT NULL, generated_pinyin bool DEFAULT false) -> pdb.query`: default prefix/initials regex-phrase query builder.
- `pinyin_regex_phrase_mode(value text, mode text, slope int DEFAULT NULL, max_expansions int DEFAULT NULL, generated_pinyin bool DEFAULT false) -> pdb.query`: explicit modes `'full'`, `'prefix'`, `'autocomplete'`, `'initials'`, and `'auto'` (automatically routes to native term/phrase/phrase_prefix when exact or terminal-prefix, falling back to regex only when needed).
- `pinyin_phrase(value text, slope int DEFAULT NULL) -> pdb.query`: native exact-syllable term/phrase query.
- `pinyin_initials_phrase(value text, slope int DEFAULT NULL) -> pdb.query`: native positional initials query.

Explicit syllable delimiters (`'`, `’`, `‘`) and tone marks/digits (`xi'an`, `xi1 an1`, `LǛ LIÁNG`) are supported.

### 6. Dictionary Inspection & Maintenance

- `pinyin_dictionary_status()`: reports bundled vs installed SHA-256 digest, modification state, frozen fast-path status, table row counts, and suffix tables.
- `pinyin_upgrade_dictionary(strategy text DEFAULT 'merge')`: reconciles base tables using `'merge'`, `'sync'`, or `'reset'`.
- `pinyin_suffix_dictionary_status(suffix text DEFAULT NULL)`: audits user suffix overlay tables for override vs redundant rows.
- `pinyin_reconcile_suffix_dictionary(suffix text, prune_redundant bool DEFAULT false)`: dry-runs or prunes suffix rows now identical to base tables.
- `pinyin_clear_suffix_cache([suffix text])`: clears cached suffix dictionary overlays in the current backend.

## Usage Examples

### With `pg_search` (BM25)

```sql
CREATE TABLE items (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  title text NOT NULL,
  pinyin text GENERATED ALWAYS AS (public.pinyin_word_romanize(title)) STORED,
  initials text GENERATED ALWAYS AS (public.pinyin_initials(title)) STORED
);

CREATE INDEX items_bm25_idx ON items
USING paradedb (
  id,
  (title::pdb.icu('stemmer=english', 'ascii_folding=true')),
  (pinyin::pdb.whitespace),
  (initials::pdb.whitespace)
);

INSERT INTO items (title) VALUES
  ('中国银行北京分行'),
  ('西安天安门广场'),
  ('广东省东莞市莞城街道');

-- Auto-routed search (full pinyin, terminal prefix, or initials)
SELECT id, title FROM items
WHERE pinyin @@@ public.pinyin_regex_phrase_mode('xi''an tian', 'auto');

-- Native exact syllable phrase search
SELECT id, title FROM items
WHERE pinyin @@@ public.pinyin_phrase('dong guan guan cheng');

-- Positional initials search
SELECT id, title FROM items
WHERE initials @@@ public.pinyin_initials_phrase('zgyh');
```

### Standalone (Without `pg_search`)

See [`examples/`](examples/) for five runnable examples that require only PostgreSQL and `pg_pinyin`:

- [`examples/01_btree_prefix_autocomplete.sql`](examples/01_btree_prefix_autocomplete.sql): B-tree `text_pattern_ops` prefix and initials autocomplete
- [`examples/02_pg_trgm_fuzzy_search.sql`](examples/02_pg_trgm_fuzzy_search.sql): `pg_trgm` fuzzy substring and typo-tolerant similarity search
- [`examples/03_native_fts_and_english_stemming.sql`](examples/03_native_fts_and_english_stemming.sql): native `tsvector`/`tsquery` FTS with Porter2 English stemming and entity-protected filtering
- [`examples/04_custom_suffix_and_smooth_upgrade.sql`](examples/04_custom_suffix_and_smooth_upgrade.sql): suffix dictionary overlays, redundancy audit, and smooth dictionary upgrades
- [`examples/05_bulk_copy_batch_without_pg_search.sql`](examples/05_bulk_copy_batch_without_pg_search.sql): staged batch ingestion with native PostgreSQL indexes

## Custom Dictionaries & Zero-Copy Fast Path

- **User-updatable base tables**: `pinyin.pinyin_mapping`, `pinyin.pinyin_words`, and `pinyin.pinyin_token` can be modified directly via SQL without rebuilding the extension.
- **Zero-copy fast path**: when base tables match the bundled dictionary untouched, lookups run directly against an embedded zero-copy binary dictionary with no per-backend SPI load. Any DML on base tables automatically switches to live table loading and respects transaction rollbacks.
- **Suffix overlay tables**: create `pinyin.pinyin_mapping_<suffix>` or `pinyin.pinyin_words_<suffix>` and pass `suffix` to romanization functions to isolate domain overrides without leaving the base fast path. Call `pinyin_clear_suffix_cache('<suffix>')` after editing suffix tables.

## SQL Baseline Patent Citation

If you use the pure SQL baseline (`sql/pinyin.sql`), please cite:

- CN115905297A: [一种支持拼音检索和排序的方法及系统](https://patents.google.com/patent/CN115905297A/zh)

```bibtex
@patent{CN115905297A,
  author  = {Liang Zhanzhao},
  title   = {一种支持拼音检索和排序的方法及系统},
  number  = {CN115905297A},
  country = {CN},
  year    = {2023},
  url     = {https://patents.google.com/patent/CN115905297A/zh}
}
```

## Acknowledgements

- Character readings: [mozillazg/pinyin-data](https://github.com/mozillazg/pinyin-data)
- Phrase readings: [mozillazg/phrase-pinyin-data](https://github.com/mozillazg/phrase-pinyin-data) and [CC-CEDICT / MDBG](https://www.mdbg.net/chinese/dictionary?page=cc-cedict)
- Full data attribution and licenses: [sql/data/NOTICE.md](sql/data/NOTICE.md)
