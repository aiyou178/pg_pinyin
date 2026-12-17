-- Upgrade pg_pinyin from 0.0.10 to 0.0.11.
--
-- Preserves all legacy function OIDs, generated columns, and user dictionary
-- customizations. Upgraded databases default to dirty = true until the operator
-- runs pinyin_upgrade_dictionary('merge'|'sync'|'reset') to reconcile base tables.

ALTER TABLE pinyin.pinyin_dictionary_meta
  ADD COLUMN IF NOT EXISTS embedded_digest text,
  ADD COLUMN IF NOT EXISTS dirty boolean NOT NULL DEFAULT true;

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

-- Roadmap Item 4: English stemming & normalization.
CREATE FUNCTION public.pinyin_english_stem(word text)
RETURNS text
AS 'MODULE_PATHNAME', 'pinyin_english_stem_wrapper'
LANGUAGE c
IMMUTABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_english_normalize(
  value text,
  stem bool DEFAULT true
)
RETURNS text
AS 'MODULE_PATHNAME', 'pinyin_english_normalize_wrapper'
LANGUAGE c
IMMUTABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_word_romanize_english(
  origin text,
  stem bool DEFAULT true
)
RETURNS text
AS 'MODULE_PATHNAME', 'pinyin_word_romanize_english_wrapper'
LANGUAGE c
IMMUTABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_word_romanize_english(
  origin text,
  suffix text,
  stem bool DEFAULT true
)
RETURNS text
AS 'MODULE_PATHNAME', 'pinyin_word_romanize_english_with_suffix_wrapper'
LANGUAGE c
IMMUTABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_word_romanize_english_batch(
  origins text[],
  stem bool DEFAULT true
)
RETURNS text[]
AS 'MODULE_PATHNAME', 'pinyin_word_romanize_english_batch_wrapper'
LANGUAGE c
STABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_word_romanize_english_batch(
  origins text[],
  suffix text,
  stem bool DEFAULT true
)
RETURNS text[]
AS 'MODULE_PATHNAME', 'pinyin_word_romanize_english_batch_with_suffix_wrapper'
LANGUAGE c
STABLE
STRICT
PARALLEL SAFE;

-- Candidate 2: Optional positional initials side field.
CREATE FUNCTION public.pinyin_initials(origin text)
RETURNS text
AS 'MODULE_PATHNAME', 'pinyin_initials_wrapper'
LANGUAGE c
IMMUTABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_initials(origin text, suffix text)
RETURNS text
AS 'MODULE_PATHNAME', 'pinyin_initials_with_suffix_wrapper'
LANGUAGE c
IMMUTABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_initials_batch(origins text[])
RETURNS text[]
AS 'MODULE_PATHNAME', 'pinyin_initials_batch_wrapper'
LANGUAGE c
STABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_initials_batch(origins text[], suffix text)
RETURNS text[]
AS 'MODULE_PATHNAME', 'pinyin_initials_batch_with_suffix_wrapper'
LANGUAGE c
STABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_initials_query_tokens(value text)
RETURNS text[]
AS 'MODULE_PATHNAME', 'pinyin_initials_query_tokens_wrapper'
LANGUAGE c
IMMUTABLE
STRICT
PARALLEL SAFE;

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

-- Refresh pg_search 0.28.1 (pdb.* slop) compatibility on upgraded databases
-- while preserving legacy function OIDs via CREATE OR REPLACE.
DO $pinyin_refresh_pg_search_028$
DECLARE
  definition text;
  slop_schema text := NULL;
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
  END IF;
END;
$pinyin_refresh_pg_search_028$;

-- Candidate 5: Opt-in entity/POS-protected conservative filtered pinyin.
CREATE FUNCTION public.pinyin_word_romanize_filtered(origin text)
RETURNS text
AS 'MODULE_PATHNAME', 'pinyin_word_romanize_filtered_wrapper'
LANGUAGE c
IMMUTABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_word_romanize_filtered(origin text, suffix text)
RETURNS text
AS 'MODULE_PATHNAME', 'pinyin_word_romanize_filtered_with_suffix_wrapper'
LANGUAGE c
IMMUTABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_word_romanize_filtered_batch(origins text[])
RETURNS text[]
AS 'MODULE_PATHNAME', 'pinyin_word_romanize_filtered_batch_wrapper'
LANGUAGE c
STABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_word_romanize_filtered_batch(origins text[], suffix text)
RETURNS text[]
AS 'MODULE_PATHNAME', 'pinyin_word_romanize_filtered_batch_with_suffix_wrapper'
LANGUAGE c
STABLE
STRICT
PARALLEL SAFE;

-- Roadmap Item 3: Smooth dictionary & suffix upgrade helpers.
CREATE FUNCTION public.pinyin_dictionary_status()
RETURNS TABLE (
  embedded_digest text,
  installed_digest text,
  is_modified bool,
  frozen_active bool,
  mapping_count bigint,
  words_count bigint,
  token_count bigint,
  suffix_tables text[]
)
AS 'MODULE_PATHNAME', 'pinyin_dictionary_status_wrapper'
LANGUAGE c
STABLE
STRICT
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_upgrade_dictionary(
  strategy text DEFAULT 'merge'
)
RETURNS TABLE (
  table_name text,
  inserted_rows bigint,
  updated_rows bigint,
  unchanged_rows bigint,
  preserved_custom_rows bigint,
  deleted_rows bigint,
  frozen_active bool
)
AS 'MODULE_PATHNAME', 'pinyin_upgrade_dictionary_wrapper'
LANGUAGE c
VOLATILE
STRICT
PARALLEL UNSAFE;

CREATE FUNCTION public.pinyin_suffix_dictionary_status(
  suffix text DEFAULT NULL
)
RETURNS TABLE (
  suffix text,
  table_name text,
  kind text,
  total_rows bigint,
  redundant_rows bigint,
  override_rows bigint,
  cached bool
)
AS 'MODULE_PATHNAME', 'pinyin_suffix_dictionary_status_wrapper'
LANGUAGE c
STABLE
PARALLEL SAFE;

CREATE FUNCTION public.pinyin_reconcile_suffix_dictionary(
  suffix text,
  prune_redundant bool DEFAULT false
)
RETURNS TABLE (
  table_name text,
  total_rows bigint,
  redundant_rows bigint,
  override_rows bigint,
  pruned_rows bigint
)
AS 'MODULE_PATHNAME', 'pinyin_reconcile_suffix_dictionary_wrapper'
LANGUAGE c
VOLATILE
STRICT
PARALLEL UNSAFE;
