#[cfg(feature = "extension")]
pgrx::pg_module_magic!();

pub mod english;
pub mod frozen_dict;
pub mod query_modes;
pub mod regex_phrase;
pub mod romanization;

#[cfg(feature = "extension")]
mod extension {
    use crate::english;
    use crate::frozen_dict::FrozenBundle;
    use crate::query_modes::{self, PinyinQueryDictionary};
    use crate::regex_phrase::{self, RegexTokenDictionary};
    use crate::romanization::{
        self, CharDictionary, CharDictionaryBuilder, CharLookup, WordLookup, WordTrie,
        WordTrieBuilder,
    };
    use std::cell::Cell;
    use std::collections::{HashMap, HashSet};
    use std::ffi::{c_char, c_int};
    use std::fs::{self, OpenOptions};
    use std::io::{self, BufWriter, Write};
    use std::mem::{ManuallyDrop, MaybeUninit};
    use std::process;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, OnceLock, RwLock};
    use std::time::{SystemTime, UNIX_EPOCH};

    use pgrx::datum::AnyElement;
    use pgrx::prelude::*;

    const DICTIONARY_SCHEMA: &str = "pinyin";
    const EMBEDDED_TOKEN_CSV: &str = include_str!("../sql/data/pinyin_token.csv");
    include!(concat!(env!("OUT_DIR"), "/embedded_dict_digest.rs"));

    #[repr(C, align(8))]
    struct AlignedBytes<T: ?Sized>(T);

    static EMBEDDED_FROZEN_BUNDLE_ALIGNED: &AlignedBytes<[u8]> = &AlignedBytes(*include_bytes!(
        concat!(env!("OUT_DIR"), "/frozen_dict.bin")
    ));
    static EMBEDDED_FROZEN_BUNDLE: OnceLock<FrozenBundle<'static>> = OnceLock::new();
    static FROZEN_META_VERSION_SQL: OnceLock<String> = OnceLock::new();
    static TEMP_CSV_SEQ: AtomicU64 = AtomicU64::new(1);

    fn embedded_frozen_bundle() -> &'static FrozenBundle<'static> {
        EMBEDDED_FROZEN_BUNDLE
            .get_or_init(|| FrozenBundle::from_bytes(&EMBEDDED_FROZEN_BUNDLE_ALIGNED.0))
    }

    fn frozen_meta_version_sql() -> &'static str {
        FROZEN_META_VERSION_SQL.get_or_init(|| {
            format!(
                "SELECT version, xmin::text::bigint, \
                        COALESCE(NOT dirty AND embedded_digest = {digest}, false) \
                 FROM {s}.pinyin_dictionary_meta WHERE singleton",
                s = DICTIONARY_SCHEMA,
                digest = sql_literal(EMBEDDED_DICT_DIGEST),
            )
        })
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    struct DictionaryVersion {
        counter: i64,
        metadata_xmin: i64,
        use_frozen: bool,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct SnapshotKey {
        address: usize,
        xmin: pg_sys::TransactionId,
        xmax: pg_sys::TransactionId,
        completions: u64,
        command: pg_sys::CommandId,
        current_command: pg_sys::CommandId,
        subtransaction: pg_sys::SubTransactionId,
    }

    thread_local! {
        static VERSION_SNAPSHOT: Cell<Option<(SnapshotKey, DictionaryVersion)>> = const { Cell::new(None) };
    }
    static CACHE_CALLBACKS: OnceLock<()> = OnceLock::new();
    static CAST_CACHE_GENERATION: AtomicU64 = AtomicU64::new(1);

    #[pg_guard]
    unsafe extern "C-unwind" fn reset_version_snapshot(
        _event: pg_sys::XactEvent::Type,
        _arg: *mut std::ffi::c_void,
    ) {
        VERSION_SNAPSHOT.with(|cache| cache.set(None));
    }

    #[pg_guard]
    unsafe extern "C-unwind" fn reset_subtransaction_snapshot(
        _event: pg_sys::SubXactEvent::Type,
        _subtransaction: pg_sys::SubTransactionId,
        _parent: pg_sys::SubTransactionId,
        _arg: *mut std::ffi::c_void,
    ) {
        VERSION_SNAPSHOT.with(|cache| cache.set(None));
    }

    #[pg_guard]
    unsafe extern "C-unwind" fn bump_cast_cache_generation(
        _arg: pg_sys::Datum,
        _cacheid: c_int,
        _hashvalue: u32,
    ) {
        CAST_CACHE_GENERATION.fetch_add(1, Ordering::Relaxed);
    }

    fn register_cache_callbacks() {
        CACHE_CALLBACKS.get_or_init(|| unsafe {
            pg_sys::RegisterXactCallback(Some(reset_version_snapshot), std::ptr::null_mut());
            pg_sys::RegisterSubXactCallback(
                Some(reset_subtransaction_snapshot),
                std::ptr::null_mut(),
            );
            pg_sys::CacheRegisterSyscacheCallback(
                pg_sys::SysCacheIdentifier::CASTSOURCETARGET as c_int,
                Some(bump_cast_cache_generation),
                pg_sys::Datum::null(),
            );
            pg_sys::CacheRegisterSyscacheCallback(
                pg_sys::SysCacheIdentifier::PROCOID as c_int,
                Some(bump_cast_cache_generation),
                pg_sys::Datum::null(),
            );
            pg_sys::CacheRegisterSyscacheCallback(
                pg_sys::SysCacheIdentifier::TYPEOID as c_int,
                Some(bump_cast_cache_generation),
                pg_sys::Datum::null(),
            );
            pg_sys::CacheRegisterSyscacheCallback(
                pg_sys::SysCacheIdentifier::AUTHMEMMEMROLE as c_int,
                Some(bump_cast_cache_generation),
                pg_sys::Datum::null(),
            );
            pg_sys::CacheRegisterSyscacheCallback(
                pg_sys::SysCacheIdentifier::AUTHOID as c_int,
                Some(bump_cast_cache_generation),
                pg_sys::Datum::null(),
            );
        });
    }

    fn snapshot_key() -> Option<SnapshotKey> {
        register_cache_callbacks();
        // Read-only SPI uses the caller's active MVCC snapshot. Do not allocate
        // an XID; workers and read-only transactions may not have one.
        unsafe {
            if !pg_sys::ActiveSnapshotSet() {
                return None;
            }
            let snapshot = pg_sys::GetActiveSnapshot();
            if (*snapshot).snapshot_type != pg_sys::SnapshotType::SNAPSHOT_MVCC
                || (*snapshot).takenDuringRecovery
            {
                return None;
            }
            Some(SnapshotKey {
                address: snapshot as usize,
                xmin: (*snapshot).xmin,
                xmax: (*snapshot).xmax,
                completions: (*snapshot).snapXactCompletionCount,
                command: (*snapshot).curcid,
                current_command: pg_sys::GetCurrentCommandId(false),
                subtransaction: pg_sys::GetCurrentSubTransactionId(),
            })
        }
    }

    #[derive(Default)]
    struct CharDictionaryCache {
        version: DictionaryVersion,
        loaded: bool,
        char_dict: Arc<CharDictionary>,
    }

    #[derive(Default)]
    struct DictionaryCache {
        version: DictionaryVersion,
        loaded: bool,
        char_dict: Arc<CharDictionary>,
        word_trie: Arc<WordTrie>,
    }

    #[derive(Default)]
    struct SuffixDictionaryCacheEntry {
        base_version: DictionaryVersion,
        relations: (u32, u32),
        char_overlay: Option<Arc<CharDictionary>>,
        words_loaded: bool,
        word_overlay: Option<Arc<WordTrie>>,
    }

    static CHAR_DICTIONARY_CACHE: OnceLock<RwLock<CharDictionaryCache>> = OnceLock::new();
    static DICTIONARY_CACHE: OnceLock<RwLock<DictionaryCache>> = OnceLock::new();
    static REGEX_TOKEN_DICTIONARY: OnceLock<RegexTokenDictionary> = OnceLock::new();
    static QUERY_TOKEN_DICTIONARY: OnceLock<PinyinQueryDictionary> = OnceLock::new();
    static SUFFIX_DICTIONARY_CACHE: OnceLock<RwLock<HashMap<String, SuffixDictionaryCacheEntry>>> =
        OnceLock::new();

    fn char_dictionary_cache() -> &'static RwLock<CharDictionaryCache> {
        CHAR_DICTIONARY_CACHE.get_or_init(|| RwLock::new(CharDictionaryCache::default()))
    }

    fn dictionary_cache() -> &'static RwLock<DictionaryCache> {
        DICTIONARY_CACHE.get_or_init(|| RwLock::new(DictionaryCache::default()))
    }

    fn regex_token_dictionary() -> &'static RegexTokenDictionary {
        REGEX_TOKEN_DICTIONARY.get_or_init(|| {
            RegexTokenDictionary::from_tokens(regex_phrase::tokens_from_pinyin_token_csv(
                EMBEDDED_TOKEN_CSV,
            ))
        })
    }

    fn query_token_dictionary() -> &'static PinyinQueryDictionary {
        QUERY_TOKEN_DICTIONARY
            .get_or_init(|| PinyinQueryDictionary::from_token_csv(EMBEDDED_TOKEN_CSV))
    }

    fn suffix_dictionary_cache() -> &'static RwLock<HashMap<String, SuffixDictionaryCacheEntry>> {
        SUFFIX_DICTIONARY_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
    }

    fn sql_literal(value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }

    fn fetch_char_dictionary_from_table(table: &str) -> CharDictionary {
        let query = format!(
            "SELECT character, pinyin FROM {schema}.{table}",
            schema = DICTIONARY_SCHEMA,
            table = table,
        );

        Spi::connect(|client| {
            let rows = match client.select(&query, None, &[]) {
                Ok(rows) => rows,
                Err(err) => error!("SPI query failed: {err}. query={query}"),
            };

            let mut builder = CharDictionaryBuilder::with_capacity(rows.len());
            for row in rows {
                let key = match row.get::<&str>(1) {
                    Ok(Some(v)) => v,
                    Ok(None) => continue,
                    Err(err) => error!("SPI row parse failed for {table}.character: {err}"),
                };
                let value = match row.get::<&str>(2) {
                    Ok(Some(v)) => v,
                    Ok(None) => continue,
                    Err(err) => error!("SPI row parse failed for {table}.pinyin: {err}"),
                };
                builder.insert(key, value);
            }

            builder.build()
        })
    }

    fn fetch_word_trie_from_table(table: &str) -> WordTrie {
        let query = format!(
            "SELECT word, pinyin FROM {schema}.{table}",
            schema = DICTIONARY_SCHEMA,
            table = table,
        );

        Spi::connect(|client| {
            let rows = match client.select(&query, None, &[]) {
                Ok(rows) => rows,
                Err(err) => error!("SPI query failed: {err}. query={query}"),
            };

            let mut builder = WordTrieBuilder::with_capacity(rows.len());
            for row in rows {
                let key = match row.get::<&str>(1) {
                    Ok(Some(v)) => v,
                    Ok(None) => continue,
                    Err(err) => error!("SPI row parse failed for {table}.word: {err}"),
                };
                let value = match row.get::<&str>(2) {
                    Ok(Some(v)) => v,
                    Ok(None) => continue,
                    Err(err) => error!("SPI row parse failed for {table}.pinyin: {err}"),
                };
                builder.insert(key, value);
            }

            builder.build()
        })
    }

    fn parse_embedded_token_rows(csv_text: &str) -> Vec<(String, i16)> {
        let mut rows = Vec::new();
        for (idx, line) in csv_text.lines().enumerate() {
            let row = line.trim_end_matches('\r');
            if row.is_empty() {
                continue;
            }
            let Some((token, category_text)) = row.split_once(',') else {
                error!(
                    "failed parsing embedded token CSV at line {}: invalid two-column format",
                    idx + 1
                );
            };
            let category: i16 = match category_text.parse() {
                Ok(v) => v,
                Err(_) => error!("invalid token category in embedded CSV: {category_text}"),
            };
            rows.push((token.to_string(), category));
        }
        rows
    }

    struct BatchInserter<'a> {
        table: &'a str,
        key_col: &'a str,
        value_col: &'a str,
        values: String,
        count: usize,
    }

    impl<'a> BatchInserter<'a> {
        fn new(table: &'a str, key_col: &'a str, value_col: &'a str) -> Self {
            Self {
                table,
                key_col,
                value_col,
                values: String::with_capacity(16 * 1024),
                count: 0,
            }
        }

        fn push(&mut self, key: &str, value: &str) {
            if self.count > 0 {
                self.values.push(',');
            }
            self.values.push('(');
            self.values.push_str(&sql_literal(key));
            self.values.push(',');
            self.values.push_str(&sql_literal(value));
            self.values.push(')');
            self.count += 1;
            if self.count >= 400 {
                self.flush();
            }
        }

        fn flush(&mut self) {
            if self.count == 0 {
                return;
            }
            let sql = format!(
                "INSERT INTO {} ({}, {}) VALUES {} \
                 ON CONFLICT ({}) DO UPDATE SET {} = EXCLUDED.{}",
                self.table,
                self.key_col,
                self.value_col,
                self.values,
                self.key_col,
                self.value_col,
                self.value_col,
            );
            if let Err(err) = Spi::run(&sql) {
                error!("failed bulk insert into {}: {err}", self.table);
            }
            self.values.clear();
            self.count = 0;
        }
    }

    fn bulk_insert_token_rows(table: &str, rows: &[(String, i16)]) {
        for chunk in rows.chunks(400) {
            let mut values = String::new();
            for (idx, (token, category)) in chunk.iter().enumerate() {
                if idx > 0 {
                    values.push(',');
                }
                values.push_str(&format!("({}, {})", sql_literal(token), category));
            }
            let sql = format!(
                "INSERT INTO {table} (character, category) VALUES {values} \
                 ON CONFLICT (character) DO UPDATE SET category = EXCLUDED.category"
            );
            if let Err(err) = Spi::run(&sql) {
                error!("failed bulk insert into {table}: {err}");
            }
        }
    }

    fn write_temp_csv_with<F>(prefix: &str, writer_fn: F) -> Result<String, String>
    where
        F: FnOnce(&mut BufWriter<fs::File>) -> io::Result<()>,
    {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TEMP_CSV_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = format!(
            "/tmp/pg_pinyin_{prefix}_{}_{}_{}.csv",
            process::id(),
            now,
            seq
        );
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|err| format!("failed creating {path}: {err}"))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        if let Err(err) = writer_fn(&mut writer).and_then(|_| writer.flush()) {
            drop(writer);
            let _ = fs::remove_file(&path);
            return Err(format!("failed writing {path}: {err}"));
        }
        Ok(path)
    }

    struct TempFileGuard(String);

    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn can_copy_from_server_file() -> bool {
        if unsafe { pg_sys::superuser() } {
            return true;
        }
        Spi::connect(|client| {
            client
                .select(
                    "SELECT pg_catalog.pg_has_role(current_user, 'pg_read_server_files', 'MEMBER')",
                    Some(1),
                    &[],
                )?
                .first()
                .get_one::<bool>()
        })
        .ok()
        .flatten()
        .unwrap_or(false)
    }

    fn try_copy_csv_with_to_table<F>(
        table: &str,
        columns: &str,
        prefix: &str,
        writer_fn: F,
    ) -> Result<(), String>
    where
        F: FnOnce(&mut BufWriter<fs::File>) -> io::Result<()>,
    {
        if !can_copy_from_server_file() {
            return Err("current role cannot COPY from server files".to_string());
        }
        let path = write_temp_csv_with(prefix, writer_fn)?;
        let _guard = TempFileGuard(path.clone());
        let sql = format!(
            "COPY {table} ({columns}) FROM {} WITH (FORMAT csv, HEADER false)",
            sql_literal(&path)
        );
        Spi::run(&sql).map_err(|err| err.to_string())
    }

    fn seed_embedded_dictionary_data() {
        let truncate_sql = format!(
            "TRUNCATE TABLE {s}.pinyin_mapping; \
             TRUNCATE TABLE {s}.pinyin_token; \
             TRUNCATE TABLE {s}.pinyin_words;",
            s = DICTIONARY_SCHEMA
        );
        if let Err(err) = Spi::run(&truncate_sql) {
            error!("failed truncating dictionary tables before seed: {err}");
        }

        let bundle = embedded_frozen_bundle();
        let copy_attempt = try_copy_csv_with_to_table(
            &format!("{DICTIONARY_SCHEMA}.pinyin_mapping"),
            "character, pinyin",
            "mapping",
            |writer| bundle.chars.write_mapping_csv(writer),
        )
        .and_then(|_| {
            try_copy_csv_with_to_table(
                &format!("{DICTIONARY_SCHEMA}.pinyin_token"),
                "character, category",
                "token",
                |writer| writer.write_all(EMBEDDED_TOKEN_CSV.as_bytes()),
            )
        })
        .and_then(|_| {
            try_copy_csv_with_to_table(
                &format!("{DICTIONARY_SCHEMA}.pinyin_words"),
                "word, pinyin",
                "words",
                |writer| bundle.words.write_words_csv(writer),
            )
        });

        if let Err(copy_err) = copy_attempt {
            let token_rows = parse_embedded_token_rows(EMBEDDED_TOKEN_CSV);

            if let Err(err) = Spi::run(&truncate_sql) {
                error!("failed truncating dictionary tables for fallback insert: {err}");
            }

            let mapping_table = format!("{DICTIONARY_SCHEMA}.pinyin_mapping");
            let mut mapping_inserter = BatchInserter::new(&mapping_table, "character", "pinyin");
            let mut ch_buf = [0u8; 4];
            bundle.chars.for_each_raw_entry(|ch, raw| {
                mapping_inserter.push(ch.encode_utf8(&mut ch_buf), raw);
            });
            mapping_inserter.flush();

            bulk_insert_token_rows(&format!("{DICTIONARY_SCHEMA}.pinyin_token"), &token_rows);

            let words_table = format!("{DICTIONARY_SCHEMA}.pinyin_words");
            let mut words_inserter = BatchInserter::new(&words_table, "word", "pinyin");
            bundle.words.for_each_entry(|word, reading| {
                words_inserter.push(word, reading);
            });
            words_inserter.flush();

            warning!("COPY-based dictionary seed failed, fallback to INSERT: {copy_err}");
        }

        let space_sql = format!(
            "INSERT INTO {s}.pinyin_mapping (character, pinyin) VALUES (' ', ' ') \
             ON CONFLICT (character) DO NOTHING",
            s = DICTIONARY_SCHEMA
        );
        if let Err(err) = Spi::run(&space_sql) {
            error!("failed ensuring space mapping row: {err}");
        }

        if has_frozen_meta_columns() {
            let meta_sql = format!(
                "INSERT INTO {s}.pinyin_dictionary_meta (singleton, version, embedded_digest, dirty) \
                 VALUES (true, 1, {digest}, false) \
                 ON CONFLICT (singleton) DO UPDATE \
                 SET version = {s}.pinyin_dictionary_meta.version + 1, \
                     embedded_digest = EXCLUDED.embedded_digest, \
                     dirty = EXCLUDED.dirty",
                s = DICTIONARY_SCHEMA,
                digest = sql_literal(EMBEDDED_DICT_DIGEST),
            );
            if let Err(err) = Spi::run(&meta_sql) {
                error!("failed recording embedded dictionary digest: {err}");
            }
            VERSION_SNAPSHOT.with(|cache| cache.set(None));
        }
    }

    fn has_frozen_meta_columns() -> bool {
        unsafe {
            let namespace_oid = pg_sys::get_namespace_oid(c"pinyin".as_ptr(), true);
            if namespace_oid == pg_sys::InvalidOid {
                return false;
            }
            let meta_relid =
                pg_sys::get_relname_relid(c"pinyin_dictionary_meta".as_ptr(), namespace_oid);
            if meta_relid == pg_sys::InvalidOid {
                return false;
            }
            let invalid = pg_sys::InvalidAttrNumber as pg_sys::AttrNumber;
            pg_sys::get_attnum(meta_relid, c"dirty".as_ptr()) != invalid
                && pg_sys::get_attnum(meta_relid, c"embedded_digest".as_ptr()) != invalid
        }
    }

    fn fetch_dictionary_version() -> DictionaryVersion {
        let key = snapshot_key();
        if let Some(key) = key {
            if let Some((_, version)) = VERSION_SNAPSHOT
                .with(Cell::get)
                .filter(|(cached, _)| *cached == key)
            {
                return version;
            }
        }
        let version = read_dictionary_version();
        // Nested mutable SPI may advance the command counter even while the
        // caller keeps the same active snapshot. Cache the post-read state.
        if let Some(key) = snapshot_key() {
            VERSION_SNAPSHOT.with(|cache| cache.set(Some((key, version))));
        }
        version
    }

    fn read_dictionary_version() -> DictionaryVersion {
        // Spi::get_one uses a mutable SPI call even for SELECT and assigns an
        // XID, which is forbidden in parallel workers. Keep these reads read-only.
        // A rolled-back subtransaction can reuse its counter, but not its row xmin.
        if has_frozen_meta_columns() {
            let sql = frozen_meta_version_sql();
            return match Spi::connect(|client| {
                client
                    .select(sql, Some(1), &[])?
                    .first()
                    .get_three::<i64, i64, bool>()
            }) {
                Ok((Some(counter), Some(metadata_xmin), Some(use_frozen))) => DictionaryVersion {
                    counter,
                    metadata_xmin,
                    use_frozen,
                },
                _ => DictionaryVersion::default(),
            };
        }

        const LEGACY_META_VERSION_SQL: &str =
            "SELECT version, xmin::text::bigint FROM pinyin.pinyin_dictionary_meta WHERE singleton";
        match Spi::connect(|client| {
            client
                .select(LEGACY_META_VERSION_SQL, Some(1), &[])?
                .first()
                .get_two::<i64, i64>()
        }) {
            Ok((Some(counter), Some(metadata_xmin))) => DictionaryVersion {
                counter,
                metadata_xmin,
                use_frozen: false,
            },
            _ => DictionaryVersion::default(),
        }
    }

    fn load_char_dictionary_snapshot(version: DictionaryVersion) -> CharDictionaryCache {
        let char_dict = Arc::new(fetch_char_dictionary_from_table("pinyin_mapping"));
        CharDictionaryCache {
            version,
            loaded: true,
            char_dict,
        }
    }

    fn with_char_dictionary_cache_for_version<R>(
        version: DictionaryVersion,
        f: impl FnOnce(&Arc<CharDictionary>) -> R,
    ) -> R {
        let lock = char_dictionary_cache();

        {
            let cache = lock
                .read()
                .expect("char dictionary cache read lock poisoned");
            if cache.loaded && cache.version == version {
                return f(&cache.char_dict);
            }
        }

        let snapshot = load_char_dictionary_snapshot(version);

        {
            let mut cache = lock
                .write()
                .expect("char dictionary cache write lock poisoned");
            if !cache.loaded || cache.version != version {
                *cache = snapshot;
            }
            f(&cache.char_dict)
        }
    }

    fn load_dictionary_snapshot(version: DictionaryVersion) -> DictionaryCache {
        let char_dict = with_char_dictionary_cache_for_version(version, Arc::clone);
        let word_trie = Arc::new(fetch_word_trie_from_table("pinyin_words"));

        DictionaryCache {
            version,
            loaded: true,
            char_dict,
            word_trie,
        }
    }

    fn with_dictionary_cache_for_version<R>(
        version: DictionaryVersion,
        f: impl FnOnce(&DictionaryCache) -> R,
    ) -> R {
        let lock = dictionary_cache();

        {
            let cache = lock.read().expect("dictionary cache read lock poisoned");
            if cache.loaded && cache.version == version {
                return f(&cache);
            }
        }

        let snapshot = load_dictionary_snapshot(version);

        {
            let mut cache = lock.write().expect("dictionary cache write lock poisoned");
            if !cache.loaded || cache.version != version {
                *cache = snapshot;
            }
            f(&cache)
        }
    }

    fn with_char_dictionary_lookup<R>(f: impl FnOnce(CharLookup<'_>) -> R) -> R {
        let version = fetch_dictionary_version();
        if version.use_frozen {
            return f(CharLookup::Frozen(embedded_frozen_bundle().chars));
        }
        with_char_dictionary_cache_for_version(version, |chars| f(CharLookup::Live(chars)))
    }

    fn with_dictionary_lookup<R>(f: impl FnOnce(CharLookup<'_>, WordLookup<'_>) -> R) -> R {
        let version = fetch_dictionary_version();
        if version.use_frozen {
            let bundle = embedded_frozen_bundle();
            return f(
                CharLookup::Frozen(bundle.chars),
                WordLookup::FrozenTrie(bundle.words),
            );
        }
        with_dictionary_cache_for_version(version, |cache| {
            f(
                CharLookup::Live(&cache.char_dict),
                WordLookup::Live(&cache.word_trie),
            )
        })
    }

    fn canonicalize_table_suffix(suffix: &str) -> Option<String> {
        let trimmed = suffix.trim();
        if trimmed.is_empty() {
            return None;
        }

        let normalized = trimmed.trim_start_matches('_');
        if normalized.is_empty() {
            error!("dictionary table suffix cannot be empty");
        }

        if !normalized
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            error!("dictionary table suffix must contain only [A-Za-z0-9_]");
        }

        if normalized.len() > 40 {
            error!("dictionary table suffix must not exceed 40 ASCII characters");
        }
        Some(format!("_{}", normalized.to_ascii_lowercase()))
    }

    fn clear_all_suffix_cache_impl() -> i64 {
        let lock = suffix_dictionary_cache();
        let mut cache = lock
            .write()
            .expect("suffix dictionary cache write lock poisoned");
        let cleared = cache.len() as i64;
        cache.clear();
        cleared
    }

    fn clear_suffix_cache_impl(suffix: &str) -> bool {
        let canonical_suffix = match canonicalize_table_suffix(suffix) {
            Some(value) => value,
            None => return false,
        };

        let lock = suffix_dictionary_cache();
        let mut cache = lock
            .write()
            .expect("suffix dictionary cache write lock poisoned");
        cache.remove(&canonical_suffix).is_some()
    }

    fn lookup_table_relid(namespace_oid: pg_sys::Oid, prefix: &str, suffix: &str) -> u32 {
        let mut name_buf = [0u8; 64];
        let total = prefix.len() + suffix.len();
        if total >= name_buf.len() {
            return 0;
        }
        name_buf[..prefix.len()].copy_from_slice(prefix.as_bytes());
        name_buf[prefix.len()..total].copy_from_slice(suffix.as_bytes());
        name_buf[total] = 0;

        unsafe {
            let relid =
                pg_sys::get_relname_relid(name_buf.as_ptr().cast::<c_char>(), namespace_oid);
            if relid == pg_sys::InvalidOid {
                return 0;
            }
            let relkind = pg_sys::get_rel_relkind(relid) as u8;
            if matches!(relkind, b'r' | b'p' | b'v' | b'm' | b'f') {
                relid.to_u32()
            } else {
                0
            }
        }
    }

    fn suffix_relations(suffix: &str) -> (u32, u32) {
        let namespace_oid = unsafe { pg_sys::get_namespace_oid(c"pinyin".as_ptr(), true) };
        if namespace_oid == pg_sys::InvalidOid {
            return (0, 0);
        }
        (
            lookup_table_relid(namespace_oid, "pinyin_mapping", suffix),
            lookup_table_relid(namespace_oid, "pinyin_words", suffix),
        )
    }

    fn get_suffix_overlays(
        suffix: &str,
        words: bool,
    ) -> (Option<Arc<CharDictionary>>, Option<Arc<WordTrie>>) {
        let version = fetch_dictionary_version();
        let relations = suffix_relations(suffix);
        let lock = suffix_dictionary_cache();

        if relations == (0, 0) {
            // Missing overlays must not occupy a backend-lifetime cache entry,
            // and avoid taking a write lock on the common absent path.
            let has_stale = lock
                .read()
                .expect("suffix cache poisoned")
                .contains_key(suffix);
            if has_stale {
                lock.write().expect("suffix cache poisoned").remove(suffix);
            }
            return (None, None);
        }

        let previous_chars = {
            let cache = lock.read().expect("suffix cache poisoned");
            if let Some(entry) = cache.get(suffix) {
                if entry.base_version == version && entry.relations == relations {
                    if !words || entry.words_loaded {
                        return (
                            entry.char_overlay.clone(),
                            if words {
                                entry.word_overlay.clone()
                            } else {
                                None
                            },
                        );
                    }
                    Some(entry.char_overlay.clone())
                } else {
                    None
                }
            } else {
                None
            }
        };

        let char_overlay = previous_chars.unwrap_or_else(|| {
            if relations.0 == 0 {
                None
            } else {
                Some(Arc::new(fetch_char_dictionary_from_table(&format!(
                    "pinyin_mapping{suffix}"
                ))))
            }
        });
        let word_overlay = if words && relations.1 != 0 {
            Some(Arc::new(fetch_word_trie_from_table(&format!(
                "pinyin_words{suffix}"
            ))))
        } else {
            None
        };
        let entry = SuffixDictionaryCacheEntry {
            base_version: version,
            relations,
            char_overlay: char_overlay.clone(),
            words_loaded: words,
            word_overlay: word_overlay.clone(),
        };
        let mut cache = lock.write().expect("suffix cache poisoned");
        cache.insert(suffix.to_string(), entry);
        (char_overlay, word_overlay)
    }

    fn pinyin_regex_phrase_patterns_impl(
        value: &str,
        generated_pinyin: bool,
    ) -> Option<Vec<String>> {
        regex_phrase::pinyin_regex_phrase_patterns(
            value,
            generated_pinyin,
            regex_token_dictionary(),
        )
    }

    enum DirectCastResult {
        Datum(pg_sys::Datum),
        Null,
        Unsupported,
    }

    #[repr(u8)]
    #[derive(Clone, Copy, Eq, PartialEq)]
    enum TokenizerCastKind {
        Unresolved = 0,
        TextArray = 1,
        Relabel = 2,
        DirectFunc = 3,
        SpiFallback = 4,
    }

    #[repr(C)]
    struct TokenizerCastCache {
        generation: u64,
        input_oid: pg_sys::Oid,
        user_id: pg_sys::Oid,
        collation: pg_sys::Oid,
        kind: TokenizerCastKind,
        fmgr_info: pg_sys::FmgrInfo,
    }

    struct MemoryContextGuard(pg_sys::MemoryContext);

    impl Drop for MemoryContextGuard {
        fn drop(&mut self) {
            unsafe {
                pg_sys::MemoryContextSwitchTo(self.0);
            }
        }
    }

    const FCINFO1_SLOTS: usize = 1 + std::mem::size_of::<pg_sys::FunctionCallInfoBaseData>()
        .div_ceil(std::mem::size_of::<pg_sys::NullableDatum>());

    #[repr(C)]
    union LocalFcInfo1 {
        fcinfo: ManuallyDrop<pg_sys::FunctionCallInfoBaseData>,
        _storage: [pg_sys::NullableDatum; FCINFO1_SLOTS],
    }

    unsafe fn check_func_execute_acl(function: pg_sys::Oid, user_id: pg_sys::Oid) {
        unsafe {
            #[cfg(feature = "pg15")]
            let permission =
                pg_sys::pg_proc_aclcheck(function, user_id, pg_sys::ACL_EXECUTE as pg_sys::AclMode);
            #[cfg(not(feature = "pg15"))]
            let permission = pg_sys::object_aclcheck(
                pg_sys::ProcedureRelationId,
                function,
                user_id,
                pg_sys::ACL_EXECUTE as pg_sys::AclMode,
            );
            if permission != pg_sys::AclResult::ACLCHECK_OK {
                pg_sys::aclcheck_error(
                    permission,
                    pg_sys::ObjectType::OBJECT_FUNCTION,
                    pg_sys::get_func_name(function),
                );
            }
        }
    }

    unsafe fn build_cast_func_expr(
        function: pg_sys::Oid,
        input_oid: pg_sys::Oid,
        caller: pg_sys::FunctionCallInfo,
    ) -> *mut pg_sys::FuncExpr {
        unsafe {
            let expression = (*(*caller).flinfo).fn_expr;
            let argument = if !expression.is_null()
                && (*expression).type_ == pg_sys::NodeTag::T_FuncExpr
            {
                pgrx::PgList::<pg_sys::Node>::from_pg((*expression.cast::<pg_sys::FuncExpr>()).args)
                    .head()
            } else {
                None
            }
            .unwrap_or_else(|| pg_sys::makeNullConst(input_oid, -1, pg_sys::InvalidOid).cast());
            let mut args = pgrx::PgList::<pg_sys::Node>::new();
            args.push(argument);
            pg_sys::makeFuncExpr(
                function,
                pg_sys::TEXTARRAYOID,
                args.into_pg(),
                (*caller).fncollation,
                pg_sys::exprCollation(argument),
                pg_sys::CoercionForm::COERCE_EXPLICIT_CAST,
            )
        }
    }

    unsafe fn invoke_direct_cast(
        info: *mut pg_sys::FmgrInfo,
        input: AnyElement,
        collation: pg_sys::Oid,
    ) -> DirectCastResult {
        unsafe {
            debug_assert!(
                std::mem::size_of::<LocalFcInfo1>()
                    >= pg_sys::SizeForFunctionCallInfo!(1).get() as usize
            );
            let mut local = MaybeUninit::<LocalFcInfo1>::zeroed().assume_init();
            let call: *mut pg_sys::FunctionCallInfoBaseData =
                std::ptr::addr_of_mut!(local.fcinfo).cast();
            pg_sys::InitFunctionCallInfoData!(
                *call,
                info,
                1,
                collation,
                std::ptr::null_mut::<pg_sys::Node>(),
                std::ptr::null_mut::<pg_sys::Node>()
            );
            std::ptr::addr_of_mut!((*call).args)
                .cast::<pg_sys::NullableDatum>()
                .write(pg_sys::NullableDatum {
                    value: input.datum(),
                    isnull: false,
                });
            let result = pg_sys::ffi::pg_guard_ffi_boundary(|| (*info).fn_addr.unwrap()(call));
            if (*call).isnull {
                DirectCastResult::Null
            } else {
                DirectCastResult::Datum(result)
            }
        }
    }

    unsafe fn resolve_direct_tokenizer_cast(
        input: AnyElement,
        caller: pg_sys::FunctionCallInfo,
    ) -> DirectCastResult {
        register_cache_callbacks();
        unsafe {
            let input_oid = input.oid();
            let user_id = pg_sys::GetUserId();

            if !caller.is_null()
                && !(*caller).flinfo.is_null()
                && !(*(*caller).flinfo).fn_mcxt.is_null()
            {
                let flinfo = (*caller).flinfo;
                let fn_mcxt = (*flinfo).fn_mcxt;
                let collation = (*caller).fncollation;
                let generation = CAST_CACHE_GENERATION.load(Ordering::Relaxed);

                let cache = if (*flinfo).fn_extra.is_null() {
                    let ptr = pg_sys::MemoryContextAllocZero(
                        fn_mcxt,
                        std::mem::size_of::<TokenizerCastCache>(),
                    )
                    .cast::<TokenizerCastCache>();
                    (*flinfo).fn_extra = ptr.cast();
                    ptr
                } else {
                    (*flinfo).fn_extra.cast::<TokenizerCastCache>()
                };

                if (*cache).kind == TokenizerCastKind::Unresolved
                    || (*cache).generation != generation
                    || (*cache).input_oid != input_oid
                    || (*cache).user_id != user_id
                    || (*cache).collation != collation
                {
                    // Reset before ACL/catalog work so an error never leaves stale cache state.
                    (*cache).kind = TokenizerCastKind::Unresolved;
                    let source = pg_sys::getBaseType(input_oid);
                    if source == pg_sys::TEXTARRAYOID {
                        (*cache).kind = TokenizerCastKind::TextArray;
                    } else {
                        let mut function = pg_sys::InvalidOid;
                        let path = pg_sys::find_coercion_pathway(
                            pg_sys::TEXTARRAYOID,
                            source,
                            pg_sys::CoercionContext::COERCION_EXPLICIT,
                            &mut function,
                        );
                        if path == pg_sys::CoercionPathType::COERCION_PATH_RELABELTYPE {
                            (*cache).kind = TokenizerCastKind::Relabel;
                        } else if path == pg_sys::CoercionPathType::COERCION_PATH_FUNC
                            && pg_sys::get_func_nargs(function) == 1
                            && pg_sys::func_volatile(function) as u8 == b'i'
                            && pg_sys::func_parallel(function) as u8 == b's'
                        {
                            check_func_execute_acl(function, user_id);
                            pg_sys::fmgr_info_cxt(
                                function,
                                std::ptr::addr_of_mut!((*cache).fmgr_info),
                                fn_mcxt,
                            );
                            // ParadeDB tokenizers read fn_expr to obtain the input typmod.
                            // Allocate it in fn_mcxt so it outlives per-tuple memory resets.
                            let cast_expression = {
                                let _guard =
                                    MemoryContextGuard(pg_sys::MemoryContextSwitchTo(fn_mcxt));
                                build_cast_func_expr(function, input_oid, caller)
                            };
                            (*cache).fmgr_info.fn_expr = cast_expression.cast();
                            (*cache).kind = TokenizerCastKind::DirectFunc;
                        } else {
                            (*cache).kind = TokenizerCastKind::SpiFallback;
                        }
                    }
                    (*cache).generation = generation;
                    (*cache).input_oid = input_oid;
                    (*cache).user_id = user_id;
                    (*cache).collation = collation;
                }

                return match (*cache).kind {
                    TokenizerCastKind::TextArray | TokenizerCastKind::Relabel => {
                        DirectCastResult::Datum(input.datum())
                    }
                    TokenizerCastKind::DirectFunc => invoke_direct_cast(
                        std::ptr::addr_of_mut!((*cache).fmgr_info),
                        input,
                        collation,
                    ),
                    TokenizerCastKind::SpiFallback | TokenizerCastKind::Unresolved => {
                        DirectCastResult::Unsupported
                    }
                };
            }

            let source = pg_sys::getBaseType(input_oid);
            if source == pg_sys::TEXTARRAYOID {
                return DirectCastResult::Datum(input.datum());
            }
            let mut function = pg_sys::InvalidOid;
            let path = pg_sys::find_coercion_pathway(
                pg_sys::TEXTARRAYOID,
                source,
                pg_sys::CoercionContext::COERCION_EXPLICIT,
                &mut function,
            );
            if path == pg_sys::CoercionPathType::COERCION_PATH_RELABELTYPE {
                return DirectCastResult::Datum(input.datum());
            }
            if path == pg_sys::CoercionPathType::COERCION_PATH_FUNC
                && pg_sys::get_func_nargs(function) == 1
                && pg_sys::func_volatile(function) as u8 == b'i'
                && pg_sys::func_parallel(function) as u8 == b's'
            {
                check_func_execute_acl(function, user_id);
                let mut info = pg_sys::FmgrInfo::default();
                pg_sys::fmgr_info(function, &mut info);
                let collation = if caller.is_null() {
                    pg_sys::InvalidOid
                } else {
                    info.fn_expr = build_cast_func_expr(function, input_oid, caller).cast();
                    (*caller).fncollation
                };
                return invoke_direct_cast(&mut info, input, collation);
            }
            DirectCastResult::Unsupported
        }
    }

    fn with_tokenizer_input_tokens<R>(
        input: AnyElement,
        fcinfo: pg_sys::FunctionCallInfo,
        f: impl FnOnce(&[&str]) -> R,
    ) -> Option<R> {
        match unsafe { resolve_direct_tokenizer_cast(input, fcinfo) } {
            DirectCastResult::Datum(datum) => {
                // The catalog coercion established TEXTARRAYOID. Decode in this call's memory context.
                let array = unsafe { Array::<&str>::from_datum(datum, false) }?;
                let mut slices = Vec::with_capacity(array.len());
                for token in array.iter() {
                    slices.push(token.unwrap_or_else(|| {
                        error!("tokenizer text[] input must not contain NULL elements")
                    }));
                }
                return Some(f(&slices));
            }
            DirectCastResult::Null => return None,
            DirectCastResult::Unsupported => {}
        }

        let args = [unsafe { pgrx::datum::DatumWithOid::new(input, input.oid()) }];
        let tokens = Spi::connect(|client| {
            client
                .select("SELECT $1::text[]", Some(1), &args)?
                .first()
                .get_one::<Vec<Option<String>>>()
        })
        .ok()
        .flatten()?;
        let owned: Vec<String> = tokens
            .into_iter()
            .map(|token| {
                token.unwrap_or_else(|| {
                    error!("tokenizer text[] input must not contain NULL elements")
                })
            })
            .collect();
        let slices: Vec<&str> = owned.iter().map(String::as_str).collect();
        Some(f(&slices))
    }

    fn anyelement_to_text(tokenizer_input: AnyElement) -> Option<String> {
        let args =
            [unsafe { pgrx::datum::DatumWithOid::new(tokenizer_input, tokenizer_input.oid()) }];
        Spi::connect(|client| {
            client
                .select("SELECT $1::text", Some(1), &args)?
                .first()
                .get_one::<String>()
        })
        .ok()
        .flatten()
    }

    fn pinyin_char_romanize_impl(origin: &str) -> String {
        with_char_dictionary_lookup(|chars| {
            romanization::romanize_chars_with_lookup(origin, chars, None)
        })
    }

    fn pinyin_char_romanize_with_suffix_impl(origin: &str, suffix: &str) -> String {
        match canonicalize_table_suffix(suffix) {
            Some(suffix) => {
                let (char_overlay, _) = get_suffix_overlays(&suffix, false);
                with_char_dictionary_lookup(|chars| {
                    romanization::romanize_chars_with_lookup(origin, chars, char_overlay.as_deref())
                })
            }
            None => pinyin_char_romanize_impl(origin),
        }
    }

    fn pinyin_word_romanize_impl(origin: &str) -> String {
        with_dictionary_lookup(|chars, words| {
            romanization::romanize_with_lookup([origin], chars, None, words, None)
        })
    }

    fn pinyin_word_romanize_with_suffix_impl(origin: &str, suffix: &str) -> String {
        match canonicalize_table_suffix(suffix) {
            Some(canonical_suffix) => {
                let (char_overlay, word_overlay) = get_suffix_overlays(&canonical_suffix, true);
                with_dictionary_lookup(|chars, words| {
                    romanization::romanize_with_lookup(
                        [origin],
                        chars,
                        char_overlay.as_deref(),
                        words,
                        word_overlay.as_deref(),
                    )
                })
            }
            None => pinyin_word_romanize_impl(origin),
        }
    }

    fn romanize_document_batch_with_dicts(
        origins: &Array<&str>,
        base_chars: CharLookup<'_>,
        overlay_chars: Option<&CharDictionary>,
        base_words: WordLookup<'_>,
        overlay_words: Option<&WordTrie>,
    ) -> Vec<Option<String>> {
        let mut scratch = Vec::new();
        let mut out = Vec::with_capacity(origins.len());
        for origin in origins.iter() {
            out.push(origin.map(|origin| {
                romanization::romanize_with_lookup_scratch(
                    [origin],
                    base_chars,
                    overlay_chars,
                    base_words,
                    overlay_words,
                    &mut scratch,
                )
            }));
        }
        out
    }

    fn romanize_english_batch_with_dicts(
        origins: &Array<&str>,
        base_chars: CharLookup<'_>,
        overlay_chars: Option<&CharDictionary>,
        base_words: WordLookup<'_>,
        overlay_words: Option<&WordTrie>,
        stem: bool,
    ) -> Vec<Option<String>> {
        let mut scratch = Vec::new();
        let mut out = Vec::with_capacity(origins.len());
        for origin in origins.iter() {
            out.push(origin.map(|origin| {
                romanization::romanize_english_with_lookup_scratch(
                    [origin],
                    base_chars,
                    overlay_chars,
                    base_words,
                    overlay_words,
                    stem,
                    &mut scratch,
                )
            }));
        }
        out
    }

    fn romanize_initials_batch_with_dicts(
        origins: &Array<&str>,
        base_chars: CharLookup<'_>,
        overlay_chars: Option<&CharDictionary>,
        base_words: WordLookup<'_>,
        overlay_words: Option<&WordTrie>,
    ) -> Vec<Option<String>> {
        let mut scratch = Vec::new();
        let mut out = Vec::with_capacity(origins.len());
        for origin in origins.iter() {
            out.push(origin.map(|origin| {
                romanization::romanize_initials_with_lookup_scratch(
                    [origin],
                    base_chars,
                    overlay_chars,
                    base_words,
                    overlay_words,
                    &mut scratch,
                )
            }));
        }
        out
    }

    fn romanize_filtered_batch_with_dicts(
        origins: &Array<&str>,
        base_chars: CharLookup<'_>,
        overlay_chars: Option<&CharDictionary>,
        base_words: WordLookup<'_>,
        overlay_words: Option<&WordTrie>,
    ) -> Vec<Option<String>> {
        let mut scratch = Vec::new();
        let mut out = Vec::with_capacity(origins.len());
        for origin in origins.iter() {
            out.push(origin.map(|origin| {
                romanization::romanize_filtered_with_lookup_scratch(
                    [origin],
                    base_chars,
                    overlay_chars,
                    base_words,
                    overlay_words,
                    &mut scratch,
                )
            }));
        }
        out
    }

    fn empty_document_batch(origins: &Array<&str>) -> Option<Vec<Option<String>>> {
        if origins.iter().all(|origin| origin.is_none()) {
            Some(vec![None; origins.len()])
        } else {
            None
        }
    }

    #[pg_extern(stable, strict, parallel_safe)]
    fn pinyin_word_romanize_batch(origins: Array<&str>) -> Vec<Option<String>> {
        if let Some(empty) = empty_document_batch(&origins) {
            return empty;
        }
        // One version check/cache snapshot per explicit batch, never per transaction.
        with_dictionary_lookup(|chars, words| {
            romanize_document_batch_with_dicts(&origins, chars, None, words, None)
        })
    }

    #[pg_extern(stable, strict, parallel_safe, name = "pinyin_word_romanize_batch")]
    fn pinyin_word_romanize_batch_with_suffix(
        origins: Array<&str>,
        suffix: &str,
    ) -> Vec<Option<String>> {
        let canonical_suffix = canonicalize_table_suffix(suffix);
        if let Some(empty) = empty_document_batch(&origins) {
            return empty;
        }
        match canonical_suffix {
            Some(canonical_suffix) => {
                let (char_overlay, word_overlay) = get_suffix_overlays(&canonical_suffix, true);
                with_dictionary_lookup(|chars, words| {
                    romanize_document_batch_with_dicts(
                        &origins,
                        chars,
                        char_overlay.as_deref(),
                        words,
                        word_overlay.as_deref(),
                    )
                })
            }
            None => with_dictionary_lookup(|chars, words| {
                romanize_document_batch_with_dicts(&origins, chars, None, words, None)
            }),
        }
    }

    fn pinyin_word_romanize_tokenizer_impl(
        tokenizer_input: AnyElement,
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> String {
        if let Some(result) = with_tokenizer_input_tokens(tokenizer_input, fcinfo, |tokens| {
            with_dictionary_lookup(|chars, words| {
                romanization::romanize_with_lookup(tokens.iter().copied(), chars, None, words, None)
            })
        }) {
            return result;
        }

        match anyelement_to_text(tokenizer_input) {
            Some(text) => pinyin_word_romanize_impl(&text),
            None => error!("tokenizer input must be castable to text[] or text"),
        }
    }

    fn pinyin_word_romanize_tokenizer_with_suffix_impl(
        tokenizer_input: AnyElement,
        suffix: &str,
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> String {
        let canonical_suffix = canonicalize_table_suffix(suffix);

        if let Some(result) = with_tokenizer_input_tokens(tokenizer_input, fcinfo, |tokens| {
            match canonical_suffix.as_deref() {
                Some(canonical_suffix) => {
                    let (char_overlay, word_overlay) = get_suffix_overlays(canonical_suffix, true);
                    with_dictionary_lookup(|chars, words| {
                        romanization::romanize_with_lookup(
                            tokens.iter().copied(),
                            chars,
                            char_overlay.as_deref(),
                            words,
                            word_overlay.as_deref(),
                        )
                    })
                }
                None => with_dictionary_lookup(|chars, words| {
                    romanization::romanize_with_lookup(
                        tokens.iter().copied(),
                        chars,
                        None,
                        words,
                        None,
                    )
                }),
            }
        }) {
            return result;
        }

        match anyelement_to_text(tokenizer_input) {
            Some(text) => match canonical_suffix.as_deref() {
                Some(canonical_suffix) => {
                    let (char_overlay, word_overlay) = get_suffix_overlays(canonical_suffix, true);
                    with_dictionary_lookup(|chars, words| {
                        romanization::romanize_with_lookup(
                            [text.as_str()],
                            chars,
                            char_overlay.as_deref(),
                            words,
                            word_overlay.as_deref(),
                        )
                    })
                }
                None => pinyin_word_romanize_impl(&text),
            },
            None => error!("tokenizer input must be castable to text[] or text"),
        }
    }

    #[pg_extern(immutable, strict, parallel_safe)]
    fn pinyin_char_romanize(origin: &str) -> String {
        pinyin_char_romanize_impl(origin)
    }

    #[pg_extern(immutable, strict, parallel_safe, name = "pinyin_char_romanize")]
    fn pinyin_char_romanize_with_suffix(origin: &str, suffix: &str) -> String {
        pinyin_char_romanize_with_suffix_impl(origin, suffix)
    }

    #[pg_extern(immutable, strict, parallel_safe)]
    fn pinyin_word_romanize(origin: &str) -> String {
        pinyin_word_romanize_impl(origin)
    }

    #[pg_extern(immutable, strict, parallel_safe, name = "pinyin_word_romanize")]
    fn pinyin_word_romanize_with_suffix(origin: &str, suffix: &str) -> String {
        pinyin_word_romanize_with_suffix_impl(origin, suffix)
    }

    #[pg_extern(immutable, strict, parallel_safe, name = "pinyin_word_romanize")]
    fn pinyin_word_romanize_with_tokenizer(
        tokenizer_input: AnyElement,
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> String {
        pinyin_word_romanize_tokenizer_impl(tokenizer_input, fcinfo)
    }

    #[pg_extern(immutable, strict, parallel_safe, name = "pinyin_word_romanize")]
    fn pinyin_word_romanize_with_tokenizer_and_suffix(
        tokenizer_input: AnyElement,
        suffix: &str,
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> String {
        pinyin_word_romanize_tokenizer_with_suffix_impl(tokenizer_input, suffix, fcinfo)
    }

    #[pg_extern(
        immutable,
        strict,
        parallel_safe,
        name = "pinyin_regex_phrase_patterns"
    )]
    fn pinyin_regex_phrase_patterns_default(value: &str) -> Option<Vec<String>> {
        pinyin_regex_phrase_patterns_impl(value, false)
    }

    #[pg_extern(
        immutable,
        strict,
        parallel_safe,
        name = "pinyin_regex_phrase_patterns"
    )]
    fn pinyin_regex_phrase_patterns_with_generated(
        value: &str,
        generated_pinyin: bool,
    ) -> Option<Vec<String>> {
        pinyin_regex_phrase_patterns_impl(value, generated_pinyin)
    }

    #[pg_extern(
        immutable,
        strict,
        parallel_safe,
        name = "pinyin_regex_phrase_patterns_mode"
    )]
    fn pinyin_regex_phrase_patterns_with_mode(
        value: &str,
        mode: &str,
        generated_pinyin: default!(bool, false),
    ) -> Vec<String> {
        if mode == "compat" {
            return pinyin_regex_phrase_patterns_impl(value, generated_pinyin).unwrap_or_default();
        }
        let mode = match query_modes::parse_mode(mode) {
            Ok(mode) => mode,
            Err(message) => {
                pgrx::ereport!(
                    ERROR,
                    pgrx::PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    message
                );
            }
        };
        query_modes::pinyin_regex_phrase_patterns(
            value,
            mode,
            generated_pinyin,
            query_token_dictionary(),
        )
    }

    #[pg_extern(volatile, parallel_unsafe, name = "pinyin_clear_suffix_cache")]
    fn pinyin_clear_suffix_cache_all() -> i64 {
        clear_all_suffix_cache_impl()
    }

    #[pg_extern(volatile, strict, parallel_unsafe, name = "pinyin_clear_suffix_cache")]
    fn pinyin_clear_suffix_cache_for_suffix(suffix: &str) -> bool {
        clear_suffix_cache_impl(suffix)
    }

    #[pg_extern(volatile, parallel_unsafe, name = "pinyin__seed_embedded_data")]
    fn pinyin_seed_embedded_data_internal() -> bool {
        seed_embedded_dictionary_data();
        true
    }

    // --- Roadmap Item 4: English stemming & normalization ---

    #[pg_extern(immutable, strict, parallel_safe)]
    fn pinyin_english_stem(word: &str) -> String {
        english::stem_english_word(word)
    }

    #[pg_extern(immutable, strict, parallel_safe)]
    fn pinyin_english_normalize(value: &str, stem: default!(bool, true)) -> String {
        english::normalize_english_text(value, stem)
    }

    #[pg_extern(immutable, strict, parallel_safe)]
    fn pinyin_word_romanize_english(origin: &str, stem: default!(bool, true)) -> String {
        let mut scratch = Vec::new();
        with_dictionary_lookup(|chars, words| {
            romanization::romanize_english_with_lookup_scratch(
                [origin],
                chars,
                None,
                words,
                None,
                stem,
                &mut scratch,
            )
        })
    }

    #[pg_extern(
        immutable,
        strict,
        parallel_safe,
        name = "pinyin_word_romanize_english"
    )]
    fn pinyin_word_romanize_english_with_suffix(
        origin: &str,
        suffix: &str,
        stem: default!(bool, true),
    ) -> String {
        let mut scratch = Vec::new();
        match canonicalize_table_suffix(suffix) {
            Some(canonical_suffix) => {
                let (char_overlay, word_overlay) = get_suffix_overlays(&canonical_suffix, true);
                with_dictionary_lookup(|chars, words| {
                    romanization::romanize_english_with_lookup_scratch(
                        [origin],
                        chars,
                        char_overlay.as_deref(),
                        words,
                        word_overlay.as_deref(),
                        stem,
                        &mut scratch,
                    )
                })
            }
            None => with_dictionary_lookup(|chars, words| {
                romanization::romanize_english_with_lookup_scratch(
                    [origin],
                    chars,
                    None,
                    words,
                    None,
                    stem,
                    &mut scratch,
                )
            }),
        }
    }

    #[pg_extern(stable, strict, parallel_safe)]
    fn pinyin_word_romanize_english_batch(
        origins: Array<&str>,
        stem: default!(bool, true),
    ) -> Vec<Option<String>> {
        if let Some(empty) = empty_document_batch(&origins) {
            return empty;
        }
        with_dictionary_lookup(|chars, words| {
            romanize_english_batch_with_dicts(&origins, chars, None, words, None, stem)
        })
    }

    #[pg_extern(
        stable,
        strict,
        parallel_safe,
        name = "pinyin_word_romanize_english_batch"
    )]
    fn pinyin_word_romanize_english_batch_with_suffix(
        origins: Array<&str>,
        suffix: &str,
        stem: default!(bool, true),
    ) -> Vec<Option<String>> {
        let canonical_suffix = canonicalize_table_suffix(suffix);
        if let Some(empty) = empty_document_batch(&origins) {
            return empty;
        }
        match canonical_suffix {
            Some(canonical_suffix) => {
                let (char_overlay, word_overlay) = get_suffix_overlays(&canonical_suffix, true);
                with_dictionary_lookup(|chars, words| {
                    romanize_english_batch_with_dicts(
                        &origins,
                        chars,
                        char_overlay.as_deref(),
                        words,
                        word_overlay.as_deref(),
                        stem,
                    )
                })
            }
            None => with_dictionary_lookup(|chars, words| {
                romanize_english_batch_with_dicts(&origins, chars, None, words, None, stem)
            }),
        }
    }

    // --- Candidate 2: Optional positional initials side field ---

    #[pg_extern(immutable, strict, parallel_safe)]
    fn pinyin_initials(origin: &str) -> String {
        let mut scratch = Vec::new();
        with_dictionary_lookup(|chars, words| {
            romanization::romanize_initials_with_lookup_scratch(
                [origin],
                chars,
                None,
                words,
                None,
                &mut scratch,
            )
        })
    }

    #[pg_extern(immutable, strict, parallel_safe, name = "pinyin_initials")]
    fn pinyin_initials_with_suffix(origin: &str, suffix: &str) -> String {
        let mut scratch = Vec::new();
        match canonicalize_table_suffix(suffix) {
            Some(canonical_suffix) => {
                let (char_overlay, word_overlay) = get_suffix_overlays(&canonical_suffix, true);
                with_dictionary_lookup(|chars, words| {
                    romanization::romanize_initials_with_lookup_scratch(
                        [origin],
                        chars,
                        char_overlay.as_deref(),
                        words,
                        word_overlay.as_deref(),
                        &mut scratch,
                    )
                })
            }
            None => with_dictionary_lookup(|chars, words| {
                romanization::romanize_initials_with_lookup_scratch(
                    [origin],
                    chars,
                    None,
                    words,
                    None,
                    &mut scratch,
                )
            }),
        }
    }

    #[pg_extern(stable, strict, parallel_safe)]
    fn pinyin_initials_batch(origins: Array<&str>) -> Vec<Option<String>> {
        if let Some(empty) = empty_document_batch(&origins) {
            return empty;
        }
        with_dictionary_lookup(|chars, words| {
            romanize_initials_batch_with_dicts(&origins, chars, None, words, None)
        })
    }

    #[pg_extern(stable, strict, parallel_safe, name = "pinyin_initials_batch")]
    fn pinyin_initials_batch_with_suffix(
        origins: Array<&str>,
        suffix: &str,
    ) -> Vec<Option<String>> {
        let canonical_suffix = canonicalize_table_suffix(suffix);
        if let Some(empty) = empty_document_batch(&origins) {
            return empty;
        }
        match canonical_suffix {
            Some(canonical_suffix) => {
                let (char_overlay, word_overlay) = get_suffix_overlays(&canonical_suffix, true);
                with_dictionary_lookup(|chars, words| {
                    romanize_initials_batch_with_dicts(
                        &origins,
                        chars,
                        char_overlay.as_deref(),
                        words,
                        word_overlay.as_deref(),
                    )
                })
            }
            None => with_dictionary_lookup(|chars, words| {
                romanize_initials_batch_with_dicts(&origins, chars, None, words, None)
            }),
        }
    }

    #[pg_extern(immutable, strict, parallel_safe)]
    fn pinyin_initials_query_tokens(value: &str) -> Vec<String> {
        if value.is_ascii() {
            let mut tokens = Vec::new();
            for ch in value.chars() {
                if ch.is_ascii_alphanumeric() {
                    tokens.push(ch.to_ascii_lowercase().to_string());
                }
            }
            return tokens;
        }
        with_dictionary_lookup(|chars, words| {
            romanization::initials_query_tokens_with_lookup(value, chars, None, words, None)
        })
    }

    // --- Candidate 5: Opt-in entity/POS-protected conservative filtered pinyin ---

    #[pg_extern(immutable, strict, parallel_safe)]
    fn pinyin_word_romanize_filtered(origin: &str) -> String {
        let mut scratch = Vec::new();
        with_dictionary_lookup(|chars, words| {
            romanization::romanize_filtered_with_lookup_scratch(
                [origin],
                chars,
                None,
                words,
                None,
                &mut scratch,
            )
        })
    }

    #[pg_extern(
        immutable,
        strict,
        parallel_safe,
        name = "pinyin_word_romanize_filtered"
    )]
    fn pinyin_word_romanize_filtered_with_suffix(origin: &str, suffix: &str) -> String {
        let mut scratch = Vec::new();
        match canonicalize_table_suffix(suffix) {
            Some(canonical_suffix) => {
                let (char_overlay, word_overlay) = get_suffix_overlays(&canonical_suffix, true);
                with_dictionary_lookup(|chars, words| {
                    romanization::romanize_filtered_with_lookup_scratch(
                        [origin],
                        chars,
                        char_overlay.as_deref(),
                        words,
                        word_overlay.as_deref(),
                        &mut scratch,
                    )
                })
            }
            None => with_dictionary_lookup(|chars, words| {
                romanization::romanize_filtered_with_lookup_scratch(
                    [origin],
                    chars,
                    None,
                    words,
                    None,
                    &mut scratch,
                )
            }),
        }
    }

    #[pg_extern(stable, strict, parallel_safe)]
    fn pinyin_word_romanize_filtered_batch(origins: Array<&str>) -> Vec<Option<String>> {
        if let Some(empty) = empty_document_batch(&origins) {
            return empty;
        }
        with_dictionary_lookup(|chars, words| {
            romanize_filtered_batch_with_dicts(&origins, chars, None, words, None)
        })
    }

    #[pg_extern(
        stable,
        strict,
        parallel_safe,
        name = "pinyin_word_romanize_filtered_batch"
    )]
    fn pinyin_word_romanize_filtered_batch_with_suffix(
        origins: Array<&str>,
        suffix: &str,
    ) -> Vec<Option<String>> {
        let canonical_suffix = canonicalize_table_suffix(suffix);
        if let Some(empty) = empty_document_batch(&origins) {
            return empty;
        }
        match canonical_suffix {
            Some(canonical_suffix) => {
                let (char_overlay, word_overlay) = get_suffix_overlays(&canonical_suffix, true);
                with_dictionary_lookup(|chars, words| {
                    romanize_filtered_batch_with_dicts(
                        &origins,
                        chars,
                        char_overlay.as_deref(),
                        words,
                        word_overlay.as_deref(),
                    )
                })
            }
            None => with_dictionary_lookup(|chars, words| {
                romanize_filtered_batch_with_dicts(&origins, chars, None, words, None)
            }),
        }
    }

    // --- Roadmap Item 3: Smooth dictionary & suffix upgrade helpers ---

    fn list_suffix_table_names() -> Vec<String> {
        let sql = "SELECT c.relname::text \
                   FROM pg_catalog.pg_class c \
                   JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                   WHERE n.nspname = 'pinyin' \
                     AND c.relkind IN ('r', 'p', 'v', 'm', 'f') \
                     AND (c.relname LIKE 'pinyin\\_mapping\\_%' ESCAPE '\\' \
                          OR c.relname LIKE 'pinyin\\_words\\_%' ESCAPE '\\') \
                   ORDER BY c.relname";
        Spi::connect(|client| {
            let rows = client.select(sql, None, &[])?;
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                if let Ok(Some(name)) = row.get::<String>(1) {
                    out.push(name);
                }
            }
            Ok::<Vec<String>, spi::Error>(out)
        })
        .unwrap_or_default()
    }

    #[pg_extern(stable, parallel_safe)]
    fn pinyin_dictionary_status() -> TableIterator<
        'static,
        (
            name!(embedded_digest, String),
            name!(installed_digest, Option<String>),
            name!(is_modified, bool),
            name!(frozen_active, bool),
            name!(mapping_count, i64),
            name!(words_count, i64),
            name!(token_count, i64),
            name!(suffix_tables, Vec<String>),
        ),
    > {
        let (installed_digest, dirty) = if has_frozen_meta_columns() {
            let meta_sql = format!(
                "SELECT embedded_digest, dirty FROM {s}.pinyin_dictionary_meta WHERE singleton",
                s = DICTIONARY_SCHEMA
            );
            match Spi::connect(|client| {
                client
                    .select(&meta_sql, Some(1), &[])?
                    .first()
                    .get_two::<String, bool>()
            }) {
                Ok((digest, Some(dirty))) => (digest, dirty),
                _ => (None, true),
            }
        } else {
            (None, true)
        };
        let frozen_active = !dirty && installed_digest.as_deref() == Some(EMBEDDED_DICT_DIGEST);
        let is_modified = !frozen_active;
        let (mapping_count, words_count, token_count) = Spi::connect(|client| {
            client
                .select(
                    "SELECT \
                       (SELECT count(*) FROM pinyin.pinyin_mapping), \
                       (SELECT count(*) FROM pinyin.pinyin_words), \
                       (SELECT count(*) FROM pinyin.pinyin_token)",
                    Some(1),
                    &[],
                )?
                .first()
                .get_three::<i64, i64, i64>()
        })
        .map(|(m, w, t)| (m.unwrap_or(0), w.unwrap_or(0), t.unwrap_or(0)))
        .unwrap_or((0, 0, 0));
        let suffix_tables = list_suffix_table_names();
        TableIterator::once((
            EMBEDDED_DICT_DIGEST.to_string(),
            installed_digest,
            is_modified,
            frozen_active,
            mapping_count,
            words_count,
            token_count,
            suffix_tables,
        ))
    }

    fn populate_upgrade_stage_tables() {
        let ddl = "\
            DROP TABLE IF EXISTS pg_temp.pinyin_upgrade_stage_mapping; \
            DROP TABLE IF EXISTS pg_temp.pinyin_upgrade_stage_words; \
            DROP TABLE IF EXISTS pg_temp.pinyin_upgrade_stage_token; \
            CREATE TEMP TABLE pinyin_upgrade_stage_mapping ( \
              character text PRIMARY KEY, \
              pinyin text NOT NULL \
            ) ON COMMIT DROP; \
            CREATE TEMP TABLE pinyin_upgrade_stage_words ( \
              word text PRIMARY KEY, \
              pinyin text NOT NULL \
            ) ON COMMIT DROP; \
            CREATE TEMP TABLE pinyin_upgrade_stage_token ( \
              character text PRIMARY KEY, \
              category smallint NOT NULL \
            ) ON COMMIT DROP;";
        if let Err(err) = Spi::run(ddl) {
            error!("failed creating upgrade staging tables: {err}");
        }

        let bundle = embedded_frozen_bundle();
        let copy_attempt = try_copy_csv_with_to_table(
            "pg_temp.pinyin_upgrade_stage_mapping",
            "character, pinyin",
            "upg_mapping",
            |writer| bundle.chars.write_mapping_csv(writer),
        )
        .and_then(|_| {
            try_copy_csv_with_to_table(
                "pg_temp.pinyin_upgrade_stage_token",
                "character, category",
                "upg_token",
                |writer| writer.write_all(EMBEDDED_TOKEN_CSV.as_bytes()),
            )
        })
        .and_then(|_| {
            try_copy_csv_with_to_table(
                "pg_temp.pinyin_upgrade_stage_words",
                "word, pinyin",
                "upg_words",
                |writer| bundle.words.write_words_csv(writer),
            )
        });

        if let Err(copy_err) = copy_attempt {
            let truncate = "TRUNCATE pg_temp.pinyin_upgrade_stage_mapping, \
                            pg_temp.pinyin_upgrade_stage_words, \
                            pg_temp.pinyin_upgrade_stage_token;";
            if let Err(err) = Spi::run(truncate) {
                error!("failed truncating upgrade stage tables for fallback: {err}");
            }
            let token_rows = parse_embedded_token_rows(EMBEDDED_TOKEN_CSV);
            let mut mapping_inserter = BatchInserter::new(
                "pg_temp.pinyin_upgrade_stage_mapping",
                "character",
                "pinyin",
            );
            let mut ch_buf = [0u8; 4];
            bundle.chars.for_each_raw_entry(|ch, raw| {
                mapping_inserter.push(ch.encode_utf8(&mut ch_buf), raw);
            });
            mapping_inserter.flush();

            bulk_insert_token_rows("pg_temp.pinyin_upgrade_stage_token", &token_rows);

            let mut words_inserter =
                BatchInserter::new("pg_temp.pinyin_upgrade_stage_words", "word", "pinyin");
            bundle.words.for_each_entry(|word, reading| {
                words_inserter.push(word, reading);
            });
            words_inserter.flush();
            warning!("COPY-based upgrade staging failed, fallback to INSERT: {copy_err}");
        }

        if let Err(err) = Spi::run(
            "INSERT INTO pg_temp.pinyin_upgrade_stage_mapping (character, pinyin) \
             VALUES (' ', ' ') ON CONFLICT (character) DO NOTHING",
        ) {
            error!("failed ensuring space row in upgrade stage: {err}");
        }
    }

    fn upgrade_single_dictionary_table(
        table: &str,
        stage: &str,
        key_col: &str,
        val_col: &str,
        strategy: &str,
    ) -> (i64, i64, i64, i64, i64) {
        let full_table = format!("{DICTIONARY_SCHEMA}.{table}");
        let diff_sql = format!(
            "SELECT \
               count(*) FILTER (WHERE l.{key_col} IS NULL), \
               count(*) FILTER (WHERE l.{key_col} IS NOT NULL AND s.{key_col} IS NOT NULL AND l.{val_col} IS NOT DISTINCT FROM s.{val_col}), \
               count(*) FILTER (WHERE l.{key_col} IS NOT NULL AND s.{key_col} IS NOT NULL AND l.{val_col} IS DISTINCT FROM s.{val_col}), \
               count(*) FILTER (WHERE s.{key_col} IS NULL) \
             FROM {stage} s \
             FULL OUTER JOIN {full_table} l ON l.{key_col} = s.{key_col}"
        );
        let (new_in_stage, same_in_both, diff_in_both, custom_extra) = Spi::connect(|client| {
            let row = client.select(&diff_sql, Some(1), &[])?.first();
            Ok::<(i64, i64, i64, i64), spi::Error>((
                row.get::<i64>(1)?.unwrap_or(0),
                row.get::<i64>(2)?.unwrap_or(0),
                row.get::<i64>(3)?.unwrap_or(0),
                row.get::<i64>(4)?.unwrap_or(0),
            ))
        })
        .unwrap_or_else(|err| error!("failed computing dictionary diff for {full_table}: {err}"));

        match strategy {
            "merge" => {
                if new_in_stage > 0 {
                    let sql = format!(
                        "INSERT INTO {full_table} ({key_col}, {val_col}) \
                         SELECT {key_col}, {val_col} FROM {stage} \
                         ON CONFLICT ({key_col}) DO NOTHING"
                    );
                    if let Err(err) = Spi::run(&sql) {
                        error!("failed merging {full_table}: {err}");
                    }
                }
                (
                    new_in_stage,
                    0,
                    same_in_both,
                    custom_extra + diff_in_both,
                    0,
                )
            }
            "sync" => {
                if new_in_stage > 0 || diff_in_both > 0 {
                    let sql = format!(
                        "INSERT INTO {full_table} ({key_col}, {val_col}) \
                         SELECT {key_col}, {val_col} FROM {stage} \
                         ON CONFLICT ({key_col}) DO UPDATE \
                         SET {val_col} = EXCLUDED.{val_col} \
                         WHERE {full_table}.{val_col} IS DISTINCT FROM EXCLUDED.{val_col}"
                    );
                    if let Err(err) = Spi::run(&sql) {
                        error!("failed syncing {full_table}: {err}");
                    }
                }
                (new_in_stage, diff_in_both, same_in_both, custom_extra, 0)
            }
            "reset" => {
                let sql = format!(
                    "TRUNCATE TABLE {full_table}; \
                     INSERT INTO {full_table} ({key_col}, {val_col}) \
                     SELECT {key_col}, {val_col} FROM {stage};"
                );
                if let Err(err) = Spi::run(&sql) {
                    error!("failed resetting {full_table}: {err}");
                }
                (new_in_stage, diff_in_both, same_in_both, 0, custom_extra)
            }
            _ => unreachable!("validated strategy"),
        }
    }

    #[pg_extern(volatile, strict, parallel_unsafe)]
    fn pinyin_upgrade_dictionary(
        strategy: default!(&str, "'merge'"),
    ) -> TableIterator<
        'static,
        (
            name!(table_name, String),
            name!(inserted_rows, i64),
            name!(updated_rows, i64),
            name!(unchanged_rows, i64),
            name!(preserved_custom_rows, i64),
            name!(deleted_rows, i64),
            name!(frozen_active, bool),
        ),
    > {
        let normalized = strategy.trim().to_ascii_lowercase();
        if !matches!(normalized.as_str(), "merge" | "sync" | "reset") {
            pgrx::ereport!(
                ERROR,
                pgrx::PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                format!(
                    "unsupported dictionary upgrade strategy {strategy:?}; expected 'merge', 'sync', or 'reset'"
                )
            );
        }

        populate_upgrade_stage_tables();

        // Serialize concurrent DML and upgrades before diffing and updating metadata.
        let lock_mode = if normalized == "reset" {
            "ACCESS EXCLUSIVE"
        } else {
            "SHARE ROW EXCLUSIVE"
        };
        let lock_sql = format!(
            "LOCK TABLE {s}.pinyin_mapping, {s}.pinyin_words, {s}.pinyin_token, {s}.pinyin_dictionary_meta IN {lock_mode} MODE",
            s = DICTIONARY_SCHEMA,
        );
        if let Err(err) = Spi::run(&lock_sql) {
            error!("failed locking dictionary tables for upgrade: {err}");
        }

        let specs = [
            (
                "pinyin_mapping",
                "pg_temp.pinyin_upgrade_stage_mapping",
                "character",
                "pinyin",
            ),
            (
                "pinyin_words",
                "pg_temp.pinyin_upgrade_stage_words",
                "word",
                "pinyin",
            ),
            (
                "pinyin_token",
                "pg_temp.pinyin_upgrade_stage_token",
                "character",
                "category",
            ),
        ];

        let mut results = Vec::with_capacity(specs.len());
        let mut total_preserved = 0i64;
        for (table, stage, key_col, val_col) in specs {
            let (ins, upd, same, preserved, del) =
                upgrade_single_dictionary_table(table, stage, key_col, val_col, &normalized);
            total_preserved += preserved;
            results.push((table.to_string(), ins, upd, same, preserved, del));
        }

        let _ = Spi::run(
            "DROP TABLE IF EXISTS pg_temp.pinyin_upgrade_stage_mapping, \
             pg_temp.pinyin_upgrade_stage_words, \
             pg_temp.pinyin_upgrade_stage_token;",
        );

        let frozen_active = has_frozen_meta_columns() && total_preserved == 0;
        if has_frozen_meta_columns() {
            let dirty_sql = if frozen_active { "false" } else { "true" };
            let meta_sql = format!(
                "INSERT INTO {s}.pinyin_dictionary_meta (singleton, version, embedded_digest, dirty) \
                 VALUES (true, 1, {digest}, {dirty_sql}) \
                 ON CONFLICT (singleton) DO UPDATE \
                 SET version = {s}.pinyin_dictionary_meta.version + 1, \
                     embedded_digest = EXCLUDED.embedded_digest, \
                     dirty = EXCLUDED.dirty",
                s = DICTIONARY_SCHEMA,
                digest = sql_literal(EMBEDDED_DICT_DIGEST),
            );
            if let Err(err) = Spi::run(&meta_sql) {
                error!("failed updating dictionary upgrade metadata: {err}");
            }
        } else {
            let meta_sql = format!(
                "INSERT INTO {s}.pinyin_dictionary_meta (singleton, version) \
                 VALUES (true, 1) \
                 ON CONFLICT (singleton) DO UPDATE \
                 SET version = {s}.pinyin_dictionary_meta.version + 1",
                s = DICTIONARY_SCHEMA,
            );
            let _ = Spi::run(&meta_sql);
        }

        VERSION_SNAPSHOT.with(|cache| cache.set(None));
        clear_all_suffix_cache_impl();

        let rows: Vec<_> = results
            .into_iter()
            .map(|(t, ins, upd, same, preserved, del)| {
                (t, ins, upd, same, preserved, del, frozen_active)
            })
            .collect();
        TableIterator::new(rows)
    }

    fn inspect_suffix_table_redundancy(
        suffix_table: &str,
        base_table: &str,
        key_col: &str,
    ) -> (i64, i64, Vec<(String, String)>, i64) {
        let sql = format!(
            "SELECT s.{key_col}, s.pinyin, b.pinyin \
             FROM {s}.{suffix_table} s \
             LEFT JOIN {s}.{base_table} b ON b.{key_col} = s.{key_col}",
            s = DICTIONARY_SCHEMA,
        );
        Spi::connect(|client| {
            let rows = client.select(&sql, None, &[])?;
            let mut total = 0i64;
            let mut redundant_count = 0i64;
            let mut seen_redundant = HashSet::new();
            let mut redundant_pairs = Vec::new();
            let mut overrides = 0i64;
            for row in rows {
                let Some(key) = row.get::<String>(1)? else {
                    continue;
                };
                let suffix_val = row.get::<String>(2)?;
                let base_val = row.get::<String>(3)?;
                total += 1;
                if let (Some(suffix_val), Some(base_val)) = (suffix_val, base_val)
                    && romanization::first_reading(&suffix_val)
                        == romanization::first_reading(&base_val)
                {
                    redundant_count += 1;
                    let pair = (key, suffix_val);
                    if seen_redundant.insert(pair.clone()) {
                        redundant_pairs.push(pair);
                    }
                } else {
                    overrides += 1;
                }
            }
            Ok::<(i64, i64, Vec<(String, String)>, i64), spi::Error>((
                total,
                redundant_count,
                redundant_pairs,
                overrides,
            ))
        })
        .unwrap_or_else(|err| error!("failed inspecting suffix table {suffix_table}: {err}"))
    }

    #[pg_extern(stable, parallel_safe)]
    fn pinyin_suffix_dictionary_status(
        suffix: default!(Option<&str>, "NULL"),
    ) -> TableIterator<
        'static,
        (
            name!(suffix, String),
            name!(table_name, String),
            name!(kind, String),
            name!(total_rows, i64),
            name!(redundant_rows, i64),
            name!(override_rows, i64),
            name!(cached, bool),
        ),
    > {
        let target_canonical: Vec<String> = match suffix {
            Some(raw) => match canonicalize_table_suffix(raw) {
                Some(canonical) => vec![canonical],
                None => Vec::new(),
            },
            None => {
                let mut suffixes = std::collections::BTreeSet::new();
                for name in list_suffix_table_names() {
                    let rest = name
                        .strip_prefix("pinyin_mapping_")
                        .or_else(|| name.strip_prefix("pinyin_words_"));
                    if let Some(rest) = rest
                        && !rest.is_empty()
                        && rest.len() <= 40
                        && rest
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                    {
                        suffixes.insert(format!("_{rest}"));
                    }
                }
                suffixes.into_iter().collect()
            }
        };

        // Snapshot cached keys and release the lock before executing any PG syscache/SPI calls.
        let cached_keys: HashSet<String> = {
            let cache_guard = suffix_dictionary_cache()
                .read()
                .expect("suffix dictionary cache read lock poisoned");
            cache_guard.keys().cloned().collect()
        };
        let mut out = Vec::new();
        for canonical in target_canonical {
            let (map_oid, word_oid) = suffix_relations(&canonical);
            let display_suffix = canonical.trim_start_matches('_').to_string();
            let cached = cached_keys.contains(&canonical);
            if map_oid != 0 {
                let table = format!("pinyin_mapping{canonical}");
                let (total, redundant_count, _, overrides) =
                    inspect_suffix_table_redundancy(&table, "pinyin_mapping", "character");
                out.push((
                    display_suffix.clone(),
                    table,
                    "mapping".to_string(),
                    total,
                    redundant_count,
                    overrides,
                    cached,
                ));
            }
            if word_oid != 0 {
                let table = format!("pinyin_words{canonical}");
                let (total, redundant_count, _, overrides) =
                    inspect_suffix_table_redundancy(&table, "pinyin_words", "word");
                out.push((
                    display_suffix,
                    table,
                    "words".to_string(),
                    total,
                    redundant_count,
                    overrides,
                    cached,
                ));
            }
        }
        TableIterator::new(out)
    }

    #[pg_extern(volatile, strict, parallel_unsafe)]
    fn pinyin_reconcile_suffix_dictionary(
        suffix: &str,
        prune_redundant: default!(bool, false),
    ) -> TableIterator<
        'static,
        (
            name!(table_name, String),
            name!(total_rows, i64),
            name!(redundant_rows, i64),
            name!(override_rows, i64),
            name!(pruned_rows, i64),
        ),
    > {
        let Some(canonical) = canonicalize_table_suffix(suffix) else {
            pgrx::ereport!(
                ERROR,
                pgrx::PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "dictionary table suffix cannot be empty"
            );
        };
        let (map_oid, word_oid) = suffix_relations(&canonical);
        let mut out = Vec::new();
        let mut pruned_any = false;

        let mut process_table = |table: String, base: &str, key_col: &str| {
            let (total, redundant_count, redundant_pairs, overrides) =
                inspect_suffix_table_redundancy(&table, base, key_col);
            let mut pruned = 0i64;
            if prune_redundant && !redundant_pairs.is_empty() {
                for chunk in redundant_pairs.chunks(200) {
                    let values = chunk
                        .iter()
                        .map(|(k, p)| {
                            format!("({}::text, {}::text)", sql_literal(k), sql_literal(p))
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    let del_sql = format!(
                        "WITH deleted AS ( \
                           DELETE FROM {s}.{table} AS t \
                           USING (VALUES {values}) AS v(k, p) \
                           WHERE t.{key_col} = v.k AND t.pinyin = v.p \
                           RETURNING 1 \
                         ) \
                         SELECT count(*) FROM deleted",
                        s = DICTIONARY_SCHEMA
                    );
                    let deleted = Spi::get_one::<i64>(&del_sql)
                        .unwrap_or_else(|err| {
                            error!("failed pruning redundant rows from {table}: {err}")
                        })
                        .unwrap_or(0);
                    pruned += deleted;
                }
                if pruned > 0 {
                    pruned_any = true;
                }
            }
            out.push((table, total, redundant_count, overrides, pruned));
        };

        if map_oid != 0 {
            process_table(
                format!("pinyin_mapping{canonical}"),
                "pinyin_mapping",
                "character",
            );
        }
        if word_oid != 0 {
            process_table(format!("pinyin_words{canonical}"), "pinyin_words", "word");
        }

        if pruned_any {
            clear_suffix_cache_impl(&canonical);
        }
        TableIterator::new(out)
    }

    extension_sql!(
        r#"
        CREATE SCHEMA IF NOT EXISTS pinyin;

        CREATE TABLE IF NOT EXISTS pinyin.pinyin_mapping (
          character text PRIMARY KEY,
          pinyin text NOT NULL
        );

        CREATE TABLE IF NOT EXISTS pinyin.pinyin_token (
          character text PRIMARY KEY,
          category smallint NOT NULL CHECK (category IN (1, 2, 3))
        );

        CREATE TABLE IF NOT EXISTS pinyin.pinyin_words (
          word text PRIMARY KEY,
          pinyin text NOT NULL
        );

        CREATE TABLE IF NOT EXISTS pinyin.pinyin_dictionary_meta (
          singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
          version bigint NOT NULL DEFAULT 1,
          embedded_digest text,
          dirty boolean NOT NULL DEFAULT true
        );

        INSERT INTO pinyin.pinyin_dictionary_meta (singleton, version, embedded_digest, dirty)
        VALUES (true, 1, NULL, true)
        ON CONFLICT (singleton) DO NOTHING;

        CREATE OR REPLACE FUNCTION pinyin.pinyin_dictionary_bump_version()
        RETURNS trigger
        LANGUAGE plpgsql
        AS $$
        BEGIN
          UPDATE pinyin.pinyin_dictionary_meta
          SET version = version + 1,
              dirty = true
          WHERE singleton;
          RETURN NULL;
        END;
        $$;

        DROP TRIGGER IF EXISTS pinyin_mapping_bump_version ON pinyin.pinyin_mapping;
        CREATE TRIGGER pinyin_mapping_bump_version
        AFTER INSERT OR UPDATE OR DELETE OR TRUNCATE ON pinyin.pinyin_mapping
        FOR EACH STATEMENT
        EXECUTE FUNCTION pinyin.pinyin_dictionary_bump_version();

        DROP TRIGGER IF EXISTS pinyin_words_bump_version ON pinyin.pinyin_words;
        CREATE TRIGGER pinyin_words_bump_version
        AFTER INSERT OR UPDATE OR DELETE OR TRUNCATE ON pinyin.pinyin_words
        FOR EACH STATEMENT
        EXECUTE FUNCTION pinyin.pinyin_dictionary_bump_version();

        DROP TRIGGER IF EXISTS pinyin_token_bump_version ON pinyin.pinyin_token;
        CREATE TRIGGER pinyin_token_bump_version
        AFTER INSERT OR UPDATE OR DELETE OR TRUNCATE ON pinyin.pinyin_token
        FOR EACH STATEMENT
        EXECUTE FUNCTION pinyin.pinyin_dictionary_bump_version();

        INSERT INTO pinyin.pinyin_mapping (character, pinyin)
        VALUES (' ', ' ')
        ON CONFLICT (character) DO NOTHING;
        "#,
        name = "pinyin_dictionary_tables",
        requires = [pinyin_seed_embedded_data_internal],
        bootstrap
    );

    extension_sql!(
        r#"
        SELECT public.pinyin__seed_embedded_data();
        "#,
        name = "pinyin_dictionary_seed",
        requires = [pinyin_seed_embedded_data_internal]
    );

    extension_sql!(
        r#"
        DO $pinyin_regex_phrase$
        BEGIN
          IF to_regtype('pdb.query') IS NOT NULL THEN
            EXECUTE $create_function$
              CREATE OR REPLACE FUNCTION public.pinyin_regex_phrase(
                value text,
                slope integer DEFAULT NULL,
                max_expansions integer DEFAULT NULL,
                generated_pinyin boolean DEFAULT false
              )
              RETURNS pdb.query
              LANGUAGE plpgsql
              STABLE
              PARALLEL SAFE
              AS $function$
              DECLARE
                patterns text[];
              BEGIN
                patterns := public.pinyin_regex_phrase_patterns(value, generated_pinyin);

                IF patterns IS NULL THEN
                  RETURN NULL;
                END IF;

                IF cardinality(patterns) = 0 THEN
                  RETURN pdb.empty();
                END IF;

                IF cardinality(patterns) = 1 THEN
                  RETURN pdb.regex(patterns[1]);
                END IF;

                IF max_expansions IS NOT NULL THEN
                  RETURN pdb.regex_phrase(patterns, COALESCE(slope, 0), max_expansions);
                END IF;

                IF slope IS NOT NULL THEN
                  RETURN pdb.regex_phrase(patterns, slope);
                END IF;

                RETURN pdb.regex_phrase(patterns);
              END;
              $function$;
            $create_function$;
          ELSE
            EXECUTE $create_function$
              CREATE OR REPLACE FUNCTION public.pinyin_regex_phrase(
                value text,
                slope integer DEFAULT NULL,
                max_expansions integer DEFAULT NULL,
                generated_pinyin boolean DEFAULT false
              )
              RETURNS text
              LANGUAGE plpgsql
              STABLE
              PARALLEL SAFE
              AS $function$
              BEGIN
                RAISE EXCEPTION
                  'public.pinyin_regex_phrase requires CREATE EXTENSION pg_search before CREATE EXTENSION pg_pinyin';
              END;
              $function$;
            $create_function$;
          END IF;
        END;
        $pinyin_regex_phrase$;
        "#,
        name = "pinyin_regex_phrase_pg_search_helper",
        requires = [pinyin_regex_phrase_patterns_with_generated]
    );

    extension_sql!(
        r#"
DO $pinyin_query_modes$
DECLARE definition text;
BEGIN
  IF to_regtype('pdb.query') IS NOT NULL THEN
    definition := $create_function$
      CREATE OR REPLACE FUNCTION public.pinyin_regex_phrase_mode(
        value text,
        mode text,
        slope integer DEFAULT NULL,
        max_expansions integer DEFAULT NULL,
        generated_pinyin boolean DEFAULT false
      )
      RETURNS pdb.query
      LANGUAGE plpgsql
      STABLE
      PARALLEL SAFE
      AS $function$
      DECLARE
        patterns text[];
        tokens text[];
        token_index integer;
        all_literals boolean := true;
        terminal_prefix boolean := false;
      BEGIN
        patterns := public.pinyin_regex_phrase_patterns_mode(value, mode, generated_pinyin);
        IF patterns IS NULL THEN
          RETURN NULL;
        END IF;
        IF cardinality(patterns) = 0 THEN
          RETURN pdb.empty();
        END IF;
        IF mode = 'auto' AND NOT generated_pinyin AND max_expansions IS NULL THEN
          -- Only canonical parser literals and a final prefix can use native queries.
          tokens := patterns;
          FOR token_index IN 1..cardinality(patterns) LOOP
            IF patterns[token_index] ~ '^[a-z]+$' THEN
              CONTINUE;
            END IF;
            all_literals := false;
            IF token_index = cardinality(patterns)
               AND patterns[token_index] ~ '^[a-z]+\.\*$' THEN
              terminal_prefix := true;
              tokens[token_index] := left(patterns[token_index], length(patterns[token_index]) - 2);
            ELSE
              EXIT;
            END IF;
          END LOOP;

          IF all_literals THEN
            IF cardinality(tokens) = 1
               AND to_regprocedure('pdb.term(text)') IS NOT NULL THEN
              RETURN pdb.term(tokens[1]);
            END IF;
            IF cardinality(tokens) > 1
               AND to_regprocedure('pdb.phrase_array(text[])') IS NOT NULL THEN
              IF slope IS NULL OR slope = 0 THEN
                RETURN pdb.phrase_array(tokens);
              END IF;
              IF slope > 0 AND to_regtype('pdb.slop') IS NOT NULL THEN
                IF to_regprocedure('pdb.query_to_slop(pdb.query,integer,boolean)') IS NOT NULL
                   AND to_regprocedure('pdb.slop_to_query(pdb.slop)') IS NOT NULL THEN
                  RETURN pdb.slop_to_query(
                    pdb.query_to_slop(pdb.phrase_array(tokens), slope, true)
                  );
                ELSIF to_regprocedure('paradedb.query_to_slop(pdb.query,integer,boolean)') IS NOT NULL
                   AND to_regprocedure('paradedb.slop_to_query(pdb.slop)') IS NOT NULL THEN
                  RETURN paradedb.slop_to_query(
                    paradedb.query_to_slop(pdb.phrase_array(tokens), slope, true)
                  );
                END IF;
              END IF;
            END IF;
          ELSIF terminal_prefix AND cardinality(tokens) > 1
                AND (slope IS NULL OR slope = 0)
                AND to_regprocedure('pdb.phrase_prefix(text[],integer)') IS NOT NULL THEN
            -- Avoid the native default of 50 without an unbounded upfront allocation.
            RETURN pdb.phrase_prefix(tokens, 16384);
          END IF;
        END IF;
        IF cardinality(patterns) = 1 THEN
          RETURN pdb.regex(patterns[1]);
        END IF;
        IF max_expansions IS NOT NULL THEN
          RETURN pdb.regex_phrase(patterns, COALESCE(slope, 0), max_expansions);
        END IF;
        IF slope IS NOT NULL THEN
          RETURN pdb.regex_phrase(patterns, slope);
        END IF;
        RETURN pdb.regex_phrase(patterns);
      END;
      $function$;
    $create_function$;
    EXECUTE definition;
  ELSE
    EXECUTE $create_function$
      CREATE OR REPLACE FUNCTION public.pinyin_regex_phrase_mode(
        value text,
        mode text,
        slope integer DEFAULT NULL,
        max_expansions integer DEFAULT NULL,
        generated_pinyin boolean DEFAULT false
      )
      RETURNS text
      LANGUAGE plpgsql
      STABLE
      PARALLEL SAFE
      AS $function$
      BEGIN
        RAISE EXCEPTION
          'public.pinyin_regex_phrase_mode requires CREATE EXTENSION pg_search before CREATE EXTENSION pg_pinyin';
      END;
      $function$;
    $create_function$;
  END IF;
END;
$pinyin_query_modes$;
        "#,
        name = "pinyin_regex_phrase_query_modes",
        requires = [pinyin_regex_phrase_patterns_with_mode]
    );

    extension_sql!(
        r#"
DO $pinyin_native_phrase$
DECLARE
  slop_schema text := NULL;
BEGIN
  IF to_regtype('pdb.query') IS NOT NULL THEN
    IF to_regtype('pdb.slop') IS NOT NULL
       AND to_regprocedure('pdb.empty()') IS NOT NULL
       AND to_regprocedure('pdb.term(text)') IS NOT NULL
       AND to_regprocedure('pdb.phrase_array(text[])') IS NOT NULL THEN
      IF to_regprocedure('pdb.query_to_slop(pdb.query,integer,boolean)') IS NOT NULL
         AND to_regprocedure('pdb.slop_to_query(pdb.slop)') IS NOT NULL THEN
        slop_schema := 'pdb';
      ELSIF to_regprocedure('paradedb.query_to_slop(pdb.query,integer,boolean)') IS NOT NULL
         AND to_regprocedure('paradedb.slop_to_query(pdb.slop)') IS NOT NULL THEN
        slop_schema := 'paradedb';
      END IF;
    END IF;

    IF slop_schema IS NOT NULL THEN
      EXECUTE format($create_function$
        CREATE OR REPLACE FUNCTION public.pinyin_phrase(
          value text,
          slope integer DEFAULT NULL
        )
        RETURNS pdb.query
        LANGUAGE plpgsql
        STABLE
        PARALLEL SAFE
        AS $function$
        DECLARE
          patterns text[];
        BEGIN
          IF value IS NULL THEN
            RETURN NULL;
          END IF;
          IF slope < 0 THEN
            RAISE EXCEPTION 'pinyin phrase slope must be non-negative'
              USING ERRCODE = '22023';
          END IF;

          patterns := public.pinyin_regex_phrase_patterns_mode(value, 'full', false);
          IF cardinality(patterns) = 0 THEN
            RETURN pdb.empty();
          END IF;
          IF cardinality(patterns) = 1 THEN
            RETURN pdb.term(patterns[1]);
          END IF;
          IF slope IS NULL OR slope = 0 THEN
            RETURN pdb.phrase_array(patterns);
          END IF;
          RETURN %1$I.slop_to_query(
            %1$I.query_to_slop(pdb.phrase_array(patterns), slope, true)
          );
        END;
        $function$;
      $create_function$, slop_schema);
    ELSE
      EXECUTE $create_function$
        CREATE OR REPLACE FUNCTION public.pinyin_phrase(
          value text,
          slope integer DEFAULT NULL
        )
        RETURNS pdb.query
        LANGUAGE plpgsql
        STABLE
        PARALLEL SAFE
        AS $function$
        BEGIN
          RAISE EXCEPTION
            'public.pinyin_phrase requires native phrase APIs; upgrade pg_search and reinstall or upgrade pg_pinyin'
            USING ERRCODE = '0A000';
        END;
        $function$;
      $create_function$;
    END IF;
  ELSE
    EXECUTE $create_function$
      CREATE OR REPLACE FUNCTION public.pinyin_phrase(
        value text,
        slope integer DEFAULT NULL
      )
      RETURNS text
      LANGUAGE plpgsql
      STABLE
      PARALLEL SAFE
      AS $function$
      BEGIN
        RAISE EXCEPTION
          'public.pinyin_phrase requires CREATE EXTENSION pg_search before CREATE EXTENSION pg_pinyin';
      END;
      $function$;
    $create_function$;
  END IF;
END;
$pinyin_native_phrase$;
        "#,
        name = "pinyin_native_phrase_pg_search_helper",
        requires = [pinyin_regex_phrase_patterns_with_mode]
    );

    extension_sql!(
        r#"
DO $pinyin_initials_phrase$
DECLARE
  slop_schema text := NULL;
BEGIN
  IF to_regtype('pdb.query') IS NOT NULL THEN
    IF to_regtype('pdb.slop') IS NOT NULL
       AND to_regprocedure('pdb.empty()') IS NOT NULL
       AND to_regprocedure('pdb.term(text)') IS NOT NULL
       AND to_regprocedure('pdb.phrase_array(text[])') IS NOT NULL THEN
      IF to_regprocedure('pdb.query_to_slop(pdb.query,integer,boolean)') IS NOT NULL
         AND to_regprocedure('pdb.slop_to_query(pdb.slop)') IS NOT NULL THEN
        slop_schema := 'pdb';
      ELSIF to_regprocedure('paradedb.query_to_slop(pdb.query,integer,boolean)') IS NOT NULL
         AND to_regprocedure('paradedb.slop_to_query(pdb.slop)') IS NOT NULL THEN
        slop_schema := 'paradedb';
      END IF;
    END IF;

    IF slop_schema IS NOT NULL THEN
      EXECUTE format($create_function$
        CREATE OR REPLACE FUNCTION public.pinyin_initials_phrase(
          value text,
          slope integer DEFAULT NULL
        )
        RETURNS pdb.query
        LANGUAGE plpgsql
        STABLE
        PARALLEL SAFE
        AS $function$
        DECLARE
          tokens text[];
        BEGIN
          IF value IS NULL THEN
            RETURN NULL;
          END IF;
          IF slope < 0 THEN
            RAISE EXCEPTION 'pinyin initials phrase slope must be non-negative'
              USING ERRCODE = '22023';
          END IF;

          tokens := public.pinyin_initials_query_tokens(value);
          IF cardinality(tokens) = 0 THEN
            RETURN pdb.empty();
          END IF;
          IF cardinality(tokens) = 1 THEN
            RETURN pdb.term(tokens[1]);
          END IF;
          IF slope IS NULL OR slope = 0 THEN
            RETURN pdb.phrase_array(tokens);
          END IF;
          RETURN %1$I.slop_to_query(
            %1$I.query_to_slop(pdb.phrase_array(tokens), slope, true)
          );
        END;
        $function$;
      $create_function$, slop_schema);
    ELSE
      EXECUTE $create_function$
        CREATE OR REPLACE FUNCTION public.pinyin_initials_phrase(
          value text,
          slope integer DEFAULT NULL
        )
        RETURNS pdb.query
        LANGUAGE plpgsql
        STABLE
        PARALLEL SAFE
        AS $function$
        BEGIN
          RAISE EXCEPTION
            'public.pinyin_initials_phrase requires native phrase APIs; upgrade pg_search and reinstall or upgrade pg_pinyin'
            USING ERRCODE = '0A000';
        END;
        $function$;
      $create_function$;
    END IF;
  ELSE
    EXECUTE $create_function$
      CREATE OR REPLACE FUNCTION public.pinyin_initials_phrase(
        value text,
        slope integer DEFAULT NULL
      )
      RETURNS text
      LANGUAGE plpgsql
      STABLE
      PARALLEL SAFE
      AS $function$
      BEGIN
        RAISE EXCEPTION
          'public.pinyin_initials_phrase requires CREATE EXTENSION pg_search before CREATE EXTENSION pg_pinyin';
      END;
      $function$;
    $create_function$;
  END IF;
END;
$pinyin_initials_phrase$;
        "#,
        name = "pinyin_initials_phrase_pg_search_helper",
        requires = [pinyin_initials_query_tokens]
    );

    #[cfg(any(test, feature = "pg_test"))]
    #[pg_schema]
    mod tests {
        use pgrx::prelude::*;

        fn seed_minimal_data() {
            Spi::run(
                "TRUNCATE TABLE pinyin.pinyin_mapping, pinyin.pinyin_token, pinyin.pinyin_words;",
            )
            .expect("failed to truncate dictionary tables");

            Spi::run(
                "INSERT INTO pinyin.pinyin_mapping (character, pinyin) VALUES
                   (' ', ' '),
                   ('我', '|wo|'),
                   ('们', '|men|'),
                   ('重', '|tong|zhong|chong|'),
                   ('起', '|qi|'),
                   ('郑', '|zheng|'),
                   ('爽', '|shuang|');",
            )
            .expect("failed to seed pinyin_mapping");

            Spi::run(
                "INSERT INTO pinyin.pinyin_words (word, pinyin) VALUES
                   ('郑爽', '|zheng| |shuang|')
                 ON CONFLICT (word) DO UPDATE SET pinyin = EXCLUDED.pinyin;",
            )
            .expect("failed to seed pinyin_words");
        }

        fn seed_suffix_tables(suffix: &str) {
            let mapping_table = format!("pinyin.pinyin_mapping{}", suffix);
            let words_table = format!("pinyin.pinyin_words{}", suffix);

            Spi::run(&format!(
                "CREATE TABLE IF NOT EXISTS {mapping_table} (
                   character text PRIMARY KEY,
                   pinyin text NOT NULL
                 )"
            ))
            .expect("failed to create suffix mapping table");

            Spi::run(&format!(
                "CREATE TABLE IF NOT EXISTS {words_table} (
                   word text PRIMARY KEY,
                   pinyin text NOT NULL
                 )"
            ))
            .expect("failed to create suffix words table");

            Spi::run(&format!(
                "TRUNCATE TABLE {mapping_table}; TRUNCATE TABLE {words_table};"
            ))
            .expect("failed to truncate suffix tables");

            Spi::run(&format!(
                "INSERT INTO {mapping_table} (character, pinyin) VALUES
                   ('郑', '|zhengx|')
                 ON CONFLICT (character) DO UPDATE SET pinyin = EXCLUDED.pinyin"
            ))
            .expect("failed to seed suffix mapping");

            Spi::run(&format!(
                "INSERT INTO {words_table} (word, pinyin) VALUES
                   ('郑爽', '|zhengx| |shuangx|')
                 ON CONFLICT (word) DO UPDATE SET pinyin = EXCLUDED.pinyin"
            ))
            .expect("failed to seed suffix words");
        }

        #[pg_test]
        fn test_pinyin_char_romanize() {
            seed_minimal_data();

            let converted =
                Spi::get_one::<String>("SELECT public.pinyin_char_romanize('我ABC们123')")
                    .expect("SPI failed")
                    .expect("no row returned");
            assert_eq!(converted, "wo abc men 123");
        }

        #[pg_test]
        fn test_pinyin_word_romanize() {
            seed_minimal_data();

            let converted = Spi::get_one::<String>("SELECT public.pinyin_word_romanize('郑爽ABC')")
                .expect("SPI failed")
                .expect("no row returned");
            assert_eq!(converted, "zheng shuang abc");
        }

        #[pg_test]
        fn test_pinyin_word_romanize_with_tokenizer_passthrough() {
            seed_minimal_data();

            let converted = Spi::get_one::<String>(
                "SELECT public.pinyin_word_romanize(ARRAY['郑爽', 'ABC']::text[])",
            )
            .expect("SPI failed")
            .expect("no row returned");
            assert_eq!(converted, "zheng shuang abc");
        }

        #[pg_test]
        fn test_dictionary_update_reflected() {
            seed_minimal_data();

            let before = Spi::get_one::<String>("SELECT public.pinyin_char_romanize('我')")
                .expect("SPI failed")
                .expect("no row returned");
            assert_eq!(before, "wo");

            Spi::run("UPDATE pinyin.pinyin_mapping SET pinyin='|wo2|' WHERE character='我'")
                .expect("failed to update mapping");

            let after = Spi::get_one::<String>("SELECT public.pinyin_char_romanize('我')")
                .expect("SPI failed")
                .expect("no row returned");
            assert_eq!(after, "wo2");
        }

        #[pg_test]
        fn test_polyphone_first_reading() {
            seed_minimal_data();

            let converted = Spi::get_one::<String>("SELECT public.pinyin_char_romanize('重起')")
                .expect("SPI failed")
                .expect("no row returned");
            assert_eq!(converted, "tong qi");
        }

        #[pg_test]
        fn test_romanize_functions_are_immutable() {
            let char_volatile = Spi::get_one::<String>(
                "SELECT p.provolatile::text
                 FROM pg_proc AS p
                 WHERE p.oid = 'public.pinyin_char_romanize(text)'::regprocedure",
            )
            .expect("SPI failed")
            .expect("no row returned");
            assert_eq!(char_volatile, "i");

            let char_suffix_volatile = Spi::get_one::<String>(
                "SELECT p.provolatile::text
                 FROM pg_proc AS p
                 WHERE p.oid = 'public.pinyin_char_romanize(text,text)'::regprocedure",
            )
            .expect("SPI failed")
            .expect("no row returned");
            assert_eq!(char_suffix_volatile, "i");

            let word_volatile = Spi::get_one::<String>(
                "SELECT p.provolatile::text
                 FROM pg_proc AS p
                 WHERE p.oid = 'public.pinyin_word_romanize(text)'::regprocedure",
            )
            .expect("SPI failed")
            .expect("no row returned");
            assert_eq!(word_volatile, "i");

            let word_suffix_volatile = Spi::get_one::<String>(
                "SELECT p.provolatile::text
                 FROM pg_proc AS p
                 WHERE p.oid = 'public.pinyin_word_romanize(text,text)'::regprocedure",
            )
            .expect("SPI failed")
            .expect("no row returned");
            assert_eq!(word_suffix_volatile, "i");

            let word_tokenizer_volatile = Spi::get_one::<String>(
                "SELECT p.provolatile::text
                 FROM pg_proc AS p
                 WHERE p.oid = 'public.pinyin_word_romanize(anyelement)'::regprocedure",
            )
            .expect("SPI failed")
            .expect("no row returned");
            assert_eq!(word_tokenizer_volatile, "i");

            let word_tokenizer_suffix_volatile = Spi::get_one::<String>(
                "SELECT p.provolatile::text
                 FROM pg_proc AS p
                 WHERE p.oid = 'public.pinyin_word_romanize(anyelement,text)'::regprocedure",
            )
            .expect("SPI failed")
            .expect("no row returned");
            assert_eq!(word_tokenizer_suffix_volatile, "i");
        }

        #[pg_test]
        fn test_generated_column_usage_raw_sql() {
            seed_minimal_data();

            Spi::run(
                "CREATE TEMP TABLE pinyin_generated_demo (
                   id bigserial PRIMARY KEY,
                   description text NOT NULL,
                   pinyin text GENERATED ALWAYS AS (public.pinyin_char_romanize(description)) STORED
                 )",
            )
            .expect("failed to create generated column demo table");

            Spi::run("INSERT INTO pinyin_generated_demo (description) VALUES ('郑爽ABC')")
                .expect("failed to insert demo row");

            let pinyin = Spi::get_one::<String>(
                "SELECT pinyin FROM pinyin_generated_demo WHERE description = '郑爽ABC'",
            )
            .expect("SPI failed")
            .expect("no row returned");
            assert_eq!(pinyin, "zheng shuang abc");
        }

        #[pg_test]
        fn test_suffix_overlay_priority() {
            seed_minimal_data();
            seed_suffix_tables("_suffix1");

            let base_char = Spi::get_one::<String>("SELECT public.pinyin_char_romanize('郑爽ABC')")
                .expect("SPI failed")
                .expect("no row returned");
            assert_eq!(base_char, "zheng shuang abc");

            let suffix_char =
                Spi::get_one::<String>("SELECT public.pinyin_char_romanize('郑爽ABC', '_suffix1')")
                    .expect("SPI failed")
                    .expect("no row returned");
            assert_eq!(suffix_char, "zhengx shuang abc");

            let suffix_word =
                Spi::get_one::<String>("SELECT public.pinyin_word_romanize('郑爽ABC', '_suffix1')")
                    .expect("SPI failed")
                    .expect("no row returned");
            assert_eq!(suffix_word, "zhengx shuangx abc");
        }

        #[pg_test]
        fn test_suffix_overlay_update_reflected_after_cache_clear() {
            seed_minimal_data();
            seed_suffix_tables("_suffix1");

            let before =
                Spi::get_one::<String>("SELECT public.pinyin_char_romanize('郑爽ABC', '_suffix1')")
                    .expect("SPI failed")
                    .expect("no row returned");
            assert_eq!(before, "zhengx shuang abc");

            Spi::run(
                "UPDATE pinyin.pinyin_mapping_suffix1
                 SET pinyin = '|zhengy|'
                 WHERE character = '郑'",
            )
            .expect("failed to update suffix mapping");

            let still_cached =
                Spi::get_one::<String>("SELECT public.pinyin_char_romanize('郑爽ABC', '_suffix1')")
                    .expect("SPI failed")
                    .expect("no row returned");
            assert_eq!(still_cached, "zhengx shuang abc");

            let cleared =
                Spi::get_one::<bool>("SELECT public.pinyin_clear_suffix_cache('_suffix1')")
                    .expect("SPI failed")
                    .expect("no row returned");
            assert!(cleared);

            let after =
                Spi::get_one::<String>("SELECT public.pinyin_char_romanize('郑爽ABC', '_suffix1')")
                    .expect("SPI failed")
                    .expect("no row returned");
            assert_eq!(after, "zhengy shuang abc");
        }

        #[pg_test]
        fn test_suffix_overlay_fallback_to_base_when_missing() {
            seed_minimal_data();

            let base_word = Spi::get_one::<String>("SELECT public.pinyin_word_romanize('郑爽ABC')")
                .expect("SPI failed")
                .expect("no row returned");

            let missing_suffix_word =
                Spi::get_one::<String>("SELECT public.pinyin_word_romanize('郑爽ABC', '_nosuch')")
                    .expect("SPI failed")
                    .expect("no row returned");

            assert_eq!(missing_suffix_word, base_word);
        }

        #[pg_test]
        fn test_frozen_fast_path_and_live_fallback() {
            Spi::run(
                "LOCK TABLE pinyin.pinyin_mapping, pinyin.pinyin_token, pinyin.pinyin_words IN SHARE ROW EXCLUSIVE MODE",
            )
            .expect("lock failed");
            let frozen_before =
                Spi::get_one::<bool>("SELECT frozen_active FROM public.pinyin_dictionary_status()")
                    .expect("SPI failed")
                    .expect("no row");
            assert!(frozen_before);

            let initial =
                Spi::get_one::<String>("SELECT public.pinyin_word_romanize('莞城负载均衡')")
                    .expect("SPI failed")
                    .expect("no row");
            assert_eq!(initial, "guan cheng fu zai jun heng");

            Spi::run("UPDATE pinyin.pinyin_words SET pinyin = 'custom guan' WHERE word = '莞城'")
                .expect("update failed");
            let frozen_after =
                Spi::get_one::<bool>("SELECT frozen_active FROM public.pinyin_dictionary_status()")
                    .expect("SPI failed")
                    .expect("no row");
            assert!(!frozen_after);

            let custom = Spi::get_one::<String>("SELECT public.pinyin_word_romanize('莞城')")
                .expect("SPI failed")
                .expect("no row");
            assert_eq!(custom, "custom guan");
        }

        #[pg_test]
        fn test_english_initials_and_filtered_sql_functions() {
            let stem = Spi::get_one::<String>("SELECT public.pinyin_english_stem('Databases')")
                .expect("SPI failed")
                .expect("no row");
            assert_eq!(stem, "databas");

            let mixed = Spi::get_one::<String>(
                "SELECT public.pinyin_word_romanize_english('PostgreSQL’s Café 银行 running')",
            )
            .expect("SPI failed")
            .expect("no row");
            assert_eq!(mixed, "postgresql cafe yin hang run");

            let initials =
                Spi::get_one::<String>("SELECT public.pinyin_initials('中国银行行长ABC')")
                    .expect("SPI failed")
                    .expect("no row");
            assert_eq!(initials, "z g y h h z a");

            let filtered = Spi::get_one::<String>(
                "SELECT public.pinyin_word_romanize_filtered('中国银行的信用卡方案')",
            )
            .expect("SPI failed")
            .expect("no row");
            assert_eq!(filtered, "zhong guo yin hang xin yong ka fang an");

            let protected_short =
                Spi::get_one::<String>("SELECT public.pinyin_word_romanize_filtered('我的银行')")
                    .expect("SPI failed")
                    .expect("no row");
            assert_eq!(protected_short, "wo de yin hang");
        }

        #[pg_test]
        fn test_dictionary_upgrade_and_suffix_reconciliation() {
            Spi::run(
                "LOCK TABLE pinyin.pinyin_mapping, pinyin.pinyin_token, pinyin.pinyin_words IN SHARE ROW EXCLUSIVE MODE",
            )
            .expect("lock failed");
            Spi::run("DELETE FROM pinyin.pinyin_words WHERE word = '莞城'").expect("delete failed");
            Spi::run("INSERT INTO pinyin.pinyin_words (word, pinyin) VALUES ('自定义词条', 'zi ding yi ci tiao')")
                .expect("insert custom failed");
            Spi::run(
                "CREATE TABLE pinyin.pinyin_words_reconcile (word text PRIMARY KEY, pinyin text NOT NULL); \
                 INSERT INTO pinyin.pinyin_words_reconcile VALUES ('银行', 'yin hang'), ('自定义词条', 'override reading');",
            )
            .expect("create suffix failed");

            let inserted = Spi::get_one::<i64>(
                "SELECT inserted_rows FROM public.pinyin_upgrade_dictionary('merge') WHERE table_name = 'pinyin_words'",
            )
            .expect("SPI failed")
            .expect("no row");
            assert_eq!(inserted, 1);

            let preserved =
                Spi::get_one::<String>("SELECT public.pinyin_word_romanize('自定义词条')")
                    .expect("SPI failed")
                    .expect("no row");
            assert_eq!(preserved, "zi ding yi ci tiao");

            let pruned = Spi::get_one::<i64>(
                "SELECT pruned_rows FROM public.pinyin_reconcile_suffix_dictionary('reconcile', true) WHERE table_name = 'pinyin_words_reconcile'",
            )
            .expect("SPI failed")
            .expect("no row");
            assert_eq!(pruned, 1);

            let remaining =
                Spi::get_one::<i64>("SELECT count(*) FROM pinyin.pinyin_words_reconcile")
                    .expect("SPI failed")
                    .expect("no row");
            assert_eq!(remaining, 1);

            // Duplicate-key suffix table without PK: pruning must only delete redundant
            // (key, pinyin) rows and preserve override rows sharing the same key.
            Spi::run(
                "CREATE TABLE pinyin.pinyin_words_dup_reconcile (word text NOT NULL, pinyin text NOT NULL); \
                 INSERT INTO pinyin.pinyin_words_dup_reconcile VALUES \
                   ('银行', 'yin hang'), \
                   ('银行', 'yin xing override'), \
                   ('银行', 'yin hang');",
            )
            .expect("create dup suffix failed");
            let dup_pruned = Spi::get_one::<i64>(
                "SELECT pruned_rows FROM public.pinyin_reconcile_suffix_dictionary('dup_reconcile', true) \
                 WHERE table_name = 'pinyin_words_dup_reconcile'",
            )
            .expect("SPI failed")
            .expect("no row");
            assert_eq!(dup_pruned, 2);
            let dup_override =
                Spi::get_one::<String>("SELECT pinyin FROM pinyin.pinyin_words_dup_reconcile")
                    .expect("SPI failed")
                    .expect("no row");
            assert_eq!(dup_override, "yin xing override");

            // Non-canonical relation names in schema pinyin must not break status discovery.
            Spi::run("CREATE TABLE pinyin.\"pinyin_words_Bad-Name\" (word text, pinyin text);")
                .expect("create non-canonical table failed");
            let discovered_ok = Spi::get_one::<i64>(
                "SELECT count(*) FROM public.pinyin_suffix_dictionary_status()",
            )
            .expect("SPI failed")
            .expect("no row");
            assert!(discovered_ok >= 2);
        }

        #[pg_test]
        fn test_bundle_derived_table_parity_and_batch_fallback() {
            Spi::run(
                "LOCK TABLE pinyin.pinyin_mapping, pinyin.pinyin_token, pinyin.pinyin_words IN SHARE ROW EXCLUSIVE MODE",
            )
            .expect("lock failed");
            let mapping_count = Spi::get_one::<i64>("SELECT count(*) FROM pinyin.pinyin_mapping")
                .expect("SPI failed")
                .expect("no row");
            let words_count = Spi::get_one::<i64>("SELECT count(*) FROM pinyin.pinyin_words")
                .expect("SPI failed")
                .expect("no row");
            let token_count = Spi::get_one::<i64>("SELECT count(*) FROM pinyin.pinyin_token")
                .expect("SPI failed")
                .expect("no row");
            assert_eq!(mapping_count, 44_436);
            assert_eq!(words_count, 196_237);
            assert_eq!(token_count, 447);

            for (ch, expected) in [
                ("〇", "|ling|yuan|xing|"),
                (" ", " "),
                ("葛", "|ge|"),
                ("𰻞", "|biang|"),
            ] {
                let actual = Spi::get_one::<String>(&format!(
                    "SELECT pinyin FROM pinyin.pinyin_mapping WHERE character = {}",
                    super::sql_literal(ch)
                ))
                .expect("SPI failed")
                .expect("missing mapping row");
                assert_eq!(actual, expected, "mapping mismatch for {ch:?}");
            }

            let diff_rows = Spi::get_one::<i64>(
                "SELECT COALESCE(SUM(inserted_rows + updated_rows + preserved_custom_rows + deleted_rows), 0)::bigint \
                 FROM public.pinyin_upgrade_dictionary('sync')",
            )
            .expect("SPI failed")
            .expect("no row");
            assert_eq!(diff_rows, 0);

            // Verify streaming BatchInserter fallback on >400 rows including quotes, spaces, and non-BMP chars.
            Spi::run(
                "CREATE TEMP TABLE pg_pinyin_batch_probe (k text PRIMARY KEY, v text NOT NULL) ON COMMIT DROP",
            )
            .expect("create temp probe table failed");
            let mut inserter = super::BatchInserter::new("pg_temp.pg_pinyin_batch_probe", "k", "v");
            for idx in 0..405 {
                inserter.push(&format!("k'{idx}"), &format!("|v'{idx}|"));
            }
            inserter.push(" ", " ");
            inserter.push("𰻞", "|bian|");
            inserter.flush();

            let probe_count =
                Spi::get_one::<i64>("SELECT count(*) FROM pg_temp.pg_pinyin_batch_probe")
                    .expect("SPI failed")
                    .expect("no row");
            assert_eq!(probe_count, 407);
            let space_val =
                Spi::get_one::<String>("SELECT v FROM pg_temp.pg_pinyin_batch_probe WHERE k = ' '")
                    .expect("SPI failed")
                    .expect("missing space probe");
            assert_eq!(space_val, " ");
        }
    }
}

#[cfg(all(feature = "extension", any(test, feature = "pg_test")))]
pub mod pg_test {
    pub fn setup(_options: Vec<&str>) {}

    pub fn postgresql_conf_options() -> Vec<&'static str> {
        vec![]
    }
}
