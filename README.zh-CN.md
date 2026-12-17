<p align="center">
  <img src="assets/logo/pg-pinyin-512.png" alt="pg_pinyin logo" width="160" height="160">
</p>

# pg_pinyin

[English README](readme.md) | [Logo](assets/logo)

`pg_pinyin` 是一个面向 PostgreSQL 的中文拼音化与拼音检索扩展，提供：

- **Rust 扩展（推荐）**：内置高覆盖度字/词典与零拷贝冻结词典快路径，支持全拼、首字母、英文词干/变音折叠、保守实体保护过滤、批量转换、`pg_search` 查询 helper 与在线自定义词典。
- **纯 SQL 基线（`sql/pinyin.sql`）**：零扩展依赖的基础拼音化实现。

## 兼容性

| 组件 | 支持版本 |
| --- | --- |
| PostgreSQL | 15 (`15.20+`), 16 (`16.16+`), 17 (`17.12+`), 18 (`18.7+`), 19 (`19.0+`) |
| `pg_search`（可选） | `0.28.1`（不安装 `pg_search` 也可独立运行） |

## 安装与升级

如需启用 `pg_search` 查询 helper，请**先**在当前数据库启用 `pg_search`，再启用 `pg_pinyin`：

```sql
-- 可选：配合 ParadeDB BM25 使用
CREATE EXTENSION IF NOT EXISTS pg_search CASCADE;

CREATE EXTENSION IF NOT EXISTS pg_pinyin;
```

从旧版本升级到 `0.0.11`（保留全部已有函数 OID、生成列和用户词典改动）：

```sql
ALTER EXTENSION pg_pinyin UPDATE TO '0.0.11';

-- 查看当前词典状态
SELECT * FROM public.pinyin_dictionary_status();

-- 按需平滑同步扩展内置词典：
-- 'merge'：仅补齐缺失词条，保留所有本地改动（最保守）
-- 'sync' ：同步扩展内置词条读音，保留用户额外新增词条
-- 'reset'：恢复为扩展内置基线并启用零拷贝冻结词典快路径
SELECT * FROM public.pinyin_upgrade_dictionary('merge');
```

## 核心 SQL 接口

### 1. 基础拼音化与批量转换

- `pinyin_char_romanize(origin text [, suffix text]) -> text`：逐字拼音化。
- `pinyin_word_romanize(origin text [, suffix text]) -> text`：词组最长匹配拼音化（保留多音词准确读音与音节边界）。
- `pinyin_word_romanize(tokenizer_input anyelement [, suffix text]) -> text`：接受分词数组或 `pdb` tokenizer 输出（如 `name::pdb.icu`）。
- `pinyin_word_romanize_batch(origins text[] [, suffix text]) -> text[]`：批量转换文档数组，单次调用共享缓存并保留 `NULL` 元素。

### 2. 英文归一化与词干提取（主要用于独立 PostgreSQL 场景）

> 使用 `pg_search` 时，无需在拼音列做英文词干提取：直接在**原文列**配置 `pg_search` 原生 `title::pdb.icu('stemmer=english', 'ascii_folding=true')`，拼音列保持 `pinyin::pdb.whitespace` 即可（`pg_pinyin` 的查询 helper 生成原始 `pdb.term` / `pdb.phrase_array` / `pdb.regex_phrase` 查询，会绕过列分词器）。以下函数主要面向**不依赖 `pg_search`** 的原生 `tsvector('simple', ...)` / B-tree / `pg_trgm` 检索（可避免 `to_tsvector('english', ...)` 误删 `a`/`an`/`he`/`me`/`she` 等与拼音音节冲突的英文停用词）。

- `pinyin_english_stem(word text) -> text`：Porter2/Snowball 英文词干提取（自动去除 `'s` / `’s` 所有格与重音符号）。
- `pinyin_english_normalize(value text, stem bool DEFAULT true) -> text`：英文重音、全角字符、连字、所有格规范化与可选词干提取。
- `pinyin_word_romanize_english(origin text [, suffix text], stem bool DEFAULT true) -> text`：中英文混合拼音化与英文词干提取。
- `pinyin_word_romanize_english_batch(origins text[] [, suffix text], stem bool DEFAULT true) -> text[]`：批量中英文混合转换。

### 3. 可选位置首字母字段

- `pinyin_initials(origin text [, suffix text]) -> text`：按多音词准确读音提取空格分隔的位置首字母（如 `中国银行 -> z g y h`）。
- `pinyin_initials_batch(origins text[] [, suffix text]) -> text[]`：批量首字母提取。
- `pinyin_initials_query_tokens(value text) -> text[]`：将首字母缩写或汉字查询拆为位置 token 数组。
- `pinyin_initials_phrase(value text, slope integer DEFAULT NULL) -> pdb.query`：生成精确的位置首字母短语查询（需启用 `pg_search`）。

### 4. 可选保守实体保护过滤

- `pinyin_word_romanize_filtered(origin text [, suffix text]) -> text`：在保留短文本（`<= 4` token）、多字词、专名与否定词的前提下，仅过滤长句中孤立结构/语气助词（如 `的`、`了`、`呢`、`吧` 等）；默认 `pinyin_word_romanize` 行为不受影响。
- `pinyin_word_romanize_filtered_batch(origins text[] [, suffix text]) -> text[]`：批量过滤转换。

### 5. `pg_search` 查询 Helper（可选）

当数据库已安装 `pg_search` 时提供：

- `pinyin_regex_phrase(value text, slope int DEFAULT NULL, max_expansions int DEFAULT NULL, generated_pinyin bool DEFAULT false) -> pdb.query`：兼容默认前缀/首字母正则短语查询。
- `pinyin_regex_phrase_mode(value text, mode text, slope int DEFAULT NULL, max_expansions int DEFAULT NULL, generated_pinyin bool DEFAULT false) -> pdb.query`：显式查询模式，支持 `'full'`、`'prefix'`、`'autocomplete'`、`'initials'` 与 `'auto'`（自动在原生 term/phrase/phrase_prefix 与正则回退间路由）。
- `pinyin_phrase(value text, slope int DEFAULT NULL) -> pdb.query`：纯原生精确音节 term/phrase 查询。
- `pinyin_initials_phrase(value text, slope int DEFAULT NULL) -> pdb.query`：位置首字母短语查询。

显式音节分隔符支持 `'`、`’`、`‘` 及声调标记（如 `xi'an`、`xi1 an1`、`LǛ LIÁNG`）。

### 6. 词典状态与维护

- `pinyin_dictionary_status()`：查看内置词典摘要、当前库状态、零拷贝冻结路径是否生效及后缀表列表。
- `pinyin_upgrade_dictionary(strategy text DEFAULT 'merge')`：按 `'merge'` / `'sync'` / `'reset'` 同步内置词典。
- `pinyin_suffix_dictionary_status(suffix text DEFAULT NULL)`：审计用户后缀词典中的覆盖行与冗余行。
- `pinyin_reconcile_suffix_dictionary(suffix text, prune_redundant bool DEFAULT false)`：干跑或清理已被基础词典覆盖的冗余后缀词条。
- `pinyin_clear_suffix_cache([suffix text])`：清理后缀词典进程内缓存。

## 使用示例

### 配合 `pg_search`（BM25）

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

-- 自动模式查询（全拼 / 末尾前缀 / 首字母）
SELECT id, title FROM items
WHERE pinyin @@@ public.pinyin_regex_phrase_mode('xi''an tian', 'auto');

-- 精确全拼短语查询
SELECT id, title FROM items
WHERE pinyin @@@ public.pinyin_phrase('dong guan guan cheng');

-- 位置首字母查询
SELECT id, title FROM items
WHERE initials @@@ public.pinyin_initials_phrase('zgyh');
```

### 独立使用（不依赖 `pg_search`）

仓库 [`examples/`](examples/) 提供 5 个无需 `pg_search` 即可直接运行的完整示例：

- [`examples/01_btree_prefix_autocomplete.sql`](examples/01_btree_prefix_autocomplete.sql)：B-tree `text_pattern_ops` 全拼与首字母前缀自动补全
- [`examples/02_pg_trgm_fuzzy_search.sql`](examples/02_pg_trgm_fuzzy_search.sql)：`pg_trgm` 模糊拼音与容错相似度排序
- [`examples/03_native_fts_and_english_stemming.sql`](examples/03_native_fts_and_english_stemming.sql)：PostgreSQL 原生 `tsvector`/`tsquery` + 英文词干提取 + 实体保护过滤
- [`examples/04_custom_suffix_and_smooth_upgrade.sql`](examples/04_custom_suffix_and_smooth_upgrade.sql)：业务后缀词典覆盖、冗余审计与平滑升级
- [`examples/05_bulk_copy_batch_without_pg_search.sql`](examples/05_bulk_copy_batch_without_pg_search.sql)：分批数组导入与原生索引构建

## 自定义词典与零拷贝快路径

- **基础词典表**：`pinyin.pinyin_mapping`、`pinyin.pinyin_words`、`pinyin.pinyin_token` 支持直接 SQL 增删改且无需重编译扩展。
- **零拷贝快路径**：当基础词典与当前扩展内置基线一致且未修改时，查询自动走只读零拷贝冻结词典，免去进程首次 SPI 加载；一旦基础表发生 DML，触发器会自动切回实时表读取（事务回滚后自动恢复）。
- **隔离后缀词典**：可在 `pinyin` schema 下创建 `pinyin_mapping_<suffix>` 或 `pinyin_words_<suffix>`，通过函数的 `suffix` 参数按业务隔离覆盖读音，不影响默认词典和冻结快路径。修改后缀表后调用 `pinyin_clear_suffix_cache('<suffix>')` 刷新缓存。

## 纯 SQL 基线与专利引用

若使用纯 SQL 基线（`sql/pinyin.sql`），请引用：

- CN115905297A：[一种支持拼音检索和排序的方法及系统](https://patents.google.com/patent/CN115905297A/zh)

```bibtex
@patent{CN115905297A,
  author  = {梁展钊},
  title   = {一种支持拼音检索和排序的方法及系统},
  number  = {CN115905297A},
  country = {CN},
  year    = {2023},
  url     = {https://patents.google.com/patent/CN115905297A/zh}
}
```

## 致谢与数据来源

- 字级读音：[mozillazg/pinyin-data](https://github.com/mozillazg/pinyin-data)
- 词组读音：[mozillazg/phrase-pinyin-data](https://github.com/mozillazg/phrase-pinyin-data) 与 [CC-CEDICT / MDBG](https://www.mdbg.net/chinese/dictionary?page=cc-cedict)
- 完整许可与数据来源声明见 [sql/data/NOTICE.md](sql/data/NOTICE.md)
