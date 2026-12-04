use unicode_normalization::UnicodeNormalization;

use crate::regex_phrase::{self, AsciiTrie, RegexTokenDictionary};

const MAX_INPUT_SCALARS: usize = 256;
const MAX_OUTPUT_TOKENS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueryMode {
    Full,
    Initials,
    Autocomplete,
    Auto,
}

pub fn parse_mode(mode: &str) -> Result<QueryMode, String> {
    match mode {
        "full" => Ok(QueryMode::Full),
        "initials" => Ok(QueryMode::Initials),
        "autocomplete" => Ok(QueryMode::Autocomplete),
        "auto" => Ok(QueryMode::Auto),
        _ => Err(format!(
            "unknown pinyin query mode {mode:?}; expected full, initials, autocomplete or auto"
        )),
    }
}

pub struct PinyinQueryDictionary {
    trie: AsciiTrie,
    compatibility_dictionary: RegexTokenDictionary,
}

impl PinyinQueryDictionary {
    pub fn from_token_csv(csv_text: &str) -> Self {
        let mut trie = AsciiTrie::new();

        for line in csv_text.lines() {
            let Some((token, category)) = line.trim_end_matches('\r').split_once(',') else {
                continue;
            };
            if category != "1" && category != "3" {
                continue;
            }
            let token = token.to_ascii_lowercase();
            trie.insert(&token);
        }

        for syllable in ["m", "n"] {
            trie.insert(syllable);
        }

        Self {
            trie,
            compatibility_dictionary: RegexTokenDictionary::from_tokens(
                regex_phrase::tokens_from_pinyin_token_csv(csv_text),
            ),
        }
    }

    #[inline]
    fn match_syllable_len(&self, value: &str) -> Option<usize> {
        self.trie.longest_match_len(value.as_bytes())
    }

    #[inline]
    fn is_prefix(&self, value: &str) -> bool {
        self.trie.lookup(value.as_bytes()).is_some()
    }

    #[inline]
    fn lookup_prefix(&self, value: &str) -> Option<(bool, bool)> {
        self.trie.lookup(value.as_bytes())
    }

    #[cfg(test)]
    fn is_syllable(&self, value: &str) -> bool {
        self.trie
            .lookup(value.as_bytes())
            .is_some_and(|(is_terminal, _)| is_terminal)
    }

    #[inline]
    fn is_proper_prefix(&self, value: &str) -> bool {
        self.trie
            .lookup(value.as_bytes())
            .is_some_and(|(_, has_children)| has_children)
    }
}

#[derive(Default)]
struct Chunk {
    text: String,
    tone_positions: Vec<usize>,
    marked_syllabic_initial: bool,
    numeric_tone: bool,
}

struct LastLetter {
    position: usize,
    raw: char,
    diaeresis: bool,
    tone: bool,
}

fn normalize_ascii_chunks(value: &str) -> Option<Vec<Chunk>> {
    let mut chunks = Vec::new();
    let mut current = Chunk::default();
    let mut last_letter: Option<LastLetter> = None;

    for byte in value.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' => {
                let character = byte.to_ascii_lowercase() as char;
                let position = current.text.len();
                current.text.push(character);
                last_letter = Some(LastLetter {
                    position,
                    raw: character,
                    diaeresis: false,
                    tone: false,
                });
            }
            b':' => {
                let last = last_letter.as_mut()?;
                if last.raw != 'u' || last.diaeresis {
                    return None;
                }
                current
                    .text
                    .replace_range(last.position..=last.position, "v");
                last.diaeresis = true;
            }
            b'0'..=b'5' => {
                if current.text.is_empty() {
                    return None;
                }
                current.numeric_tone = true;
                chunks.push(std::mem::take(&mut current));
                last_letter = None;
            }
            b'\'' | b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r' => {
                if !current.text.is_empty() {
                    chunks.push(std::mem::take(&mut current));
                }
                last_letter = None;
            }
            _ => return None,
        }
    }

    if !current.text.is_empty() {
        chunks.push(current);
    }
    Some(chunks)
}

fn normalize_chunks(value: &str) -> Option<Vec<Chunk>> {
    if value.is_ascii() {
        if value.len() > MAX_INPUT_SCALARS {
            return None;
        }
        return normalize_ascii_chunks(value);
    }
    if value.chars().take(MAX_INPUT_SCALARS + 1).count() > MAX_INPUT_SCALARS {
        return None;
    }

    let mut chunks = Vec::new();
    let mut current = Chunk::default();
    let mut last_letter: Option<LastLetter> = None;
    let lower = value.to_lowercase();

    for character in lower.nfd() {
        match character {
            'a'..='z' => {
                let position = current.text.len();
                current.text.push(character);
                last_letter = Some(LastLetter {
                    position,
                    raw: character,
                    diaeresis: false,
                    tone: false,
                });
            }
            '\u{0308}' | ':' => {
                let last = last_letter.as_mut()?;
                if last.raw != 'u' || last.diaeresis || (character == ':' && last.tone) {
                    return None;
                }
                current
                    .text
                    .replace_range(last.position..=last.position, "v");
                last.diaeresis = true;
            }
            '\u{0300}' | '\u{0301}' | '\u{0304}' | '\u{030c}' => {
                let last = last_letter.as_mut()?;
                if last.tone || !matches!(last.raw, 'a' | 'e' | 'i' | 'o' | 'u' | 'v' | 'm' | 'n') {
                    return None;
                }
                last.tone = true;
                current.tone_positions.push(last.position);
                current.marked_syllabic_initial |= matches!(last.raw, 'm' | 'n');
            }
            '0'..='5' => {
                if current.text.is_empty() {
                    return None;
                }
                current.numeric_tone = true;
                chunks.push(std::mem::take(&mut current));
                last_letter = None;
            }
            '\'' | '\u{2018}' | '\u{2019}' => {
                if !current.text.is_empty() {
                    chunks.push(std::mem::take(&mut current));
                }
                last_letter = None;
            }
            separator if separator.is_whitespace() => {
                if !current.text.is_empty() {
                    chunks.push(std::mem::take(&mut current));
                }
                last_letter = None;
            }
            _ => return None,
        }
    }

    if !current.text.is_empty() {
        chunks.push(current);
    }
    if chunks.iter().any(|chunk| {
        chunk.marked_syllabic_initial && !matches!(chunk.text.as_str(), "m" | "n" | "ng")
    }) {
        return None;
    }
    Some(chunks)
}

fn full_syllable_spans(
    chunk: &Chunk,
    dictionary: &PinyinQueryDictionary,
    token_limit: usize,
) -> Option<Vec<(usize, usize)>> {
    let mut spans = Vec::new();
    let mut position = 0;

    while position < chunk.text.len() {
        let Some(length) = dictionary.match_syllable_len(&chunk.text[position..]) else {
            return recover_full_syllable_spans(chunk, dictionary, token_limit);
        };
        if tone_count(chunk, position, position + length) > 1 {
            return None;
        }
        spans.push((position, position + length));
        if spans.len() > token_limit {
            return None;
        }
        position += length;
    }

    if chunk.numeric_tone {
        let &(start, end) = spans.last()?;
        if tone_count(chunk, start, end) != 0 {
            return None;
        }
    }
    Some(spans)
}

#[cold]
fn recover_full_syllable_spans(
    chunk: &Chunk,
    dictionary: &PinyinQueryDictionary,
    token_limit: usize,
) -> Option<Vec<(usize, usize)>> {
    let length = chunk.text.len();
    let mut tones = vec![0; length + 1];
    for &position in &chunk.tone_positions {
        tones[position + 1] = 1;
    }
    for position in 1..=length {
        tones[position] += tones[position - 1];
    }

    let candidate_ends = |start: usize| {
        let tones = &tones;
        dictionary
            .trie
            .matching_prefix_lengths(&chunk.text.as_bytes()[start..])
            .map(move |width| start + width)
            .filter(move |&end| {
                let allowed_tones = usize::from(!chunk.numeric_tone || end != length);
                tones[end] - tones[start] <= allowed_tones
            })
    };

    // Compute the minimum remaining token cost once, then take the longest
    // viable syllable at each step within the remaining budget.
    let unreachable = token_limit + 1;
    let mut suffix_tokens = vec![unreachable; length + 1];
    suffix_tokens[length] = 0;
    for start in (0..length).rev() {
        for end in candidate_ends(start) {
            suffix_tokens[start] = suffix_tokens[start].min(1 + suffix_tokens[end]);
        }
    }
    if suffix_tokens[0] > token_limit {
        return None;
    }

    let mut spans = Vec::with_capacity(suffix_tokens[0]);
    let mut start = 0;
    while start < length {
        let remaining = token_limit - spans.len();
        let end = candidate_ends(start)
            .filter(|&end| suffix_tokens[end] < remaining)
            .last()?;
        spans.push((start, end));
        start = end;
    }
    Some(spans)
}

fn tone_count(chunk: &Chunk, start: usize, end: usize) -> usize {
    chunk
        .tone_positions
        .iter()
        .filter(|&&position| start <= position && position < end)
        .count()
}

fn append_auto_full_tokens(
    chunk: &Chunk,
    dictionary: &PinyinQueryDictionary,
    final_chunk: bool,
    tokens: &mut Vec<(String, bool)>,
) -> Option<()> {
    let spans = full_syllable_spans(chunk, dictionary, MAX_OUTPUT_TOKENS - tokens.len())?;
    for (start, end) in spans {
        let token = &chunk.text[start..end];
        let tones = tone_count(chunk, start, end);
        let final_syllable = end == chunk.text.len();
        // Bare m/n may be an initial; a numeric tone belongs only to this chunk's last span.
        if matches!(token, "m" | "n")
            && !(final_chunk && final_syllable)
            && tones == 0
            && !(chunk.numeric_tone && final_syllable)
        {
            return None;
        }
        let prefix = final_chunk
            && final_syllable
            && tones == 0
            && !chunk.numeric_tone
            && dictionary.is_proper_prefix(token);
        tokens.push((token.to_string(), prefix));
    }
    Some(())
}

fn auto_tokens(
    chunks: &[Chunk],
    dictionary: &PinyinQueryDictionary,
) -> Option<Vec<(String, bool)>> {
    let mut tokens = Vec::new();

    for (chunk_index, chunk) in chunks.iter().enumerate() {
        let final_chunk = chunk_index + 1 == chunks.len();
        if !final_chunk || chunk.numeric_tone {
            append_auto_full_tokens(chunk, dictionary, final_chunk, &mut tokens)?;
        } else {
            let chunk_start = tokens.len();
            let mut position = 0;
            while position < chunk.text.len() {
                let remainder = &chunk.text[position..];
                // A legal syllable can still be unfinished: "an" also prefixes "ang".
                let tones = tone_count(chunk, position, chunk.text.len());
                if tones <= 1
                    && let Some((is_syllable, is_proper_prefix)) =
                        dictionary.lookup_prefix(remainder)
                {
                    let prefix = !is_syllable || (tones == 0 && is_proper_prefix);
                    tokens.push((remainder.to_string(), prefix));
                    break;
                }
                let Some(length) = dictionary.match_syllable_len(remainder) else {
                    tokens.truncate(chunk_start);
                    append_auto_full_tokens(chunk, dictionary, final_chunk, &mut tokens)?;
                    break;
                };
                if tone_count(chunk, position, position + length) > 1 {
                    return None;
                }
                let token = &remainder[..length];
                if matches!(token, "m" | "n")
                    && position + length != chunk.text.len()
                    && tone_count(chunk, position, position + length) == 0
                {
                    return None;
                }
                let prefix = position + length == chunk.text.len()
                    && tone_count(chunk, position, position + length) == 0
                    && dictionary.is_proper_prefix(token);
                tokens.push((token.to_string(), prefix));
                position += length;
                if tokens.len() > MAX_OUTPUT_TOKENS {
                    return None;
                }
            }
        }

        if tokens.len() > MAX_OUTPUT_TOKENS {
            return None;
        }
    }

    // Several unmarked single letters are low-confidence initials, including vowels.
    if tokens.len() > 1
        && tokens.iter().all(|(token, _)| token.len() == 1)
        && chunks
            .iter()
            .all(|chunk| chunk.tone_positions.is_empty() && !chunk.numeric_tone)
    {
        return None;
    }

    Some(tokens)
}

fn compatibility_patterns(
    chunks: &[Chunk],
    generated_pinyin: bool,
    dictionary: &PinyinQueryDictionary,
) -> Vec<String> {
    let mut patterns = Vec::new();
    for chunk in chunks {
        if !dictionary
            .compatibility_dictionary
            .append_patterns_for_lower_chunk(
                &chunk.text,
                generated_pinyin,
                MAX_OUTPUT_TOKENS,
                &mut patterns,
            )
        {
            return Vec::new();
        }
    }
    patterns
}

fn auto_patterns(
    chunks: &[Chunk],
    generated_pinyin: bool,
    dictionary: &PinyinQueryDictionary,
) -> Vec<String> {
    if generated_pinyin {
        if chunks.iter().any(|chunk| {
            (!chunk.tone_positions.is_empty() || chunk.numeric_tone)
                && full_syllable_spans(chunk, dictionary, MAX_OUTPUT_TOKENS).is_none()
        }) {
            return Vec::new();
        }
        return compatibility_patterns(chunks, true, dictionary);
    }

    if let Some(tokens) = auto_tokens(chunks, dictionary) {
        return tokens
            .into_iter()
            .map(
                |(token, prefix)| {
                    if prefix { format!("{token}.*") } else { token }
                },
            )
            .collect();
    }
    // A low-confidence later chunk must not erase earlier tone-confirmed spans.
    let mut patterns = Vec::new();
    for (chunk_index, chunk) in chunks.iter().enumerate() {
        let final_chunk = chunk_index + 1 == chunks.len();
        if !chunk.tone_positions.is_empty() || chunk.numeric_tone {
            let chunk_tokens = if final_chunk {
                auto_tokens(std::slice::from_ref(chunk), dictionary)
            } else {
                let mut tokens = Vec::new();
                append_auto_full_tokens(chunk, dictionary, false, &mut tokens).map(|()| tokens)
            };
            if let Some(tokens) = chunk_tokens {
                patterns.extend(tokens.into_iter().map(|(token, prefix)| {
                    if prefix { format!("{token}.*") } else { token }
                }));
            } else if full_syllable_spans(chunk, dictionary, MAX_OUTPUT_TOKENS).is_some() {
                patterns.extend(compatibility_patterns(
                    std::slice::from_ref(chunk),
                    false,
                    dictionary,
                ));
            } else {
                return Vec::new();
            }
        } else {
            patterns.extend(compatibility_patterns(
                std::slice::from_ref(chunk),
                false,
                dictionary,
            ));
        }
    }
    if patterns.len() > MAX_OUTPUT_TOKENS {
        Vec::new()
    } else {
        patterns
    }
}

pub fn pinyin_regex_phrase_patterns(
    value: &str,
    mode: QueryMode,
    generated_pinyin: bool,
    dictionary: &PinyinQueryDictionary,
) -> Vec<String> {
    let Some(chunks) = normalize_chunks(value) else {
        return Vec::new();
    };
    if mode == QueryMode::Auto {
        return auto_patterns(&chunks, generated_pinyin, dictionary);
    }
    let mut tokens: Vec<(String, bool)> = Vec::new();

    for (chunk_index, chunk) in chunks.iter().enumerate() {
        match mode {
            QueryMode::Initials => {
                if (!chunk.tone_positions.is_empty() || chunk.numeric_tone)
                    && full_syllable_spans(chunk, dictionary, MAX_OUTPUT_TOKENS).is_none()
                {
                    return Vec::new();
                }
                let initials = if matches!(chunk.text.as_str(), "zh" | "ch" | "sh") {
                    vec![chunk.text.as_str()]
                } else {
                    (0..chunk.text.len())
                        .map(|index| &chunk.text[index..index + 1])
                        .collect()
                };
                for initial in initials {
                    if !dictionary.is_prefix(initial) {
                        return Vec::new();
                    }
                    tokens.push((initial.to_string(), true));
                }
            }
            QueryMode::Full | QueryMode::Autocomplete => {
                let chunk_start = tokens.len();
                if mode == QueryMode::Autocomplete
                    && chunk_index + 1 == chunks.len()
                    && !chunk.numeric_tone
                {
                    let mut position = 0;
                    while position < chunk.text.len() {
                        let remainder = &chunk.text[position..];
                        // Keep a valid final prefix whole: "yon" must not become "yo" + "n".
                        if dictionary.is_prefix(remainder) {
                            if tone_count(chunk, position, chunk.text.len()) > 1 {
                                return Vec::new();
                            }
                            tokens.push((remainder.to_string(), true));
                            position = chunk.text.len();
                        } else if let Some(length) = dictionary.match_syllable_len(remainder) {
                            if tone_count(chunk, position, position + length) > 1 {
                                return Vec::new();
                            }
                            tokens.push((remainder[..length].to_string(), false));
                            position += length;
                        } else {
                            // Retry the whole chunk, including any leading tokens.
                            tokens.truncate(chunk_start);
                            break;
                        }
                        if tokens.len() > MAX_OUTPUT_TOKENS {
                            return Vec::new();
                        }
                    }
                }
                if tokens.len() == chunk_start {
                    let Some(spans) =
                        full_syllable_spans(chunk, dictionary, MAX_OUTPUT_TOKENS - chunk_start)
                    else {
                        return Vec::new();
                    };
                    tokens.extend(
                        spans
                            .into_iter()
                            .map(|(start, end)| (chunk.text[start..end].to_string(), false)),
                    );
                }
            }
            QueryMode::Auto => unreachable!("auto mode is handled before the per-chunk loop"),
        }

        if tokens.len() > MAX_OUTPUT_TOKENS {
            return Vec::new();
        }
    }

    if mode == QueryMode::Autocomplete
        && let Some((_, prefix)) = tokens.last_mut()
    {
        *prefix = true;
    }

    tokens
        .into_iter()
        .map(|(token, prefix)| match (generated_pinyin, prefix) {
            (false, false) => token,
            (false, true) => format!("{token}.*"),
            (true, false) => format!(r"({token}|.*\|{token}\|.*)"),
            (true, true) => format!(r"({token}.*|.*\|{token}[^|]*\|.*)"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dictionary() -> PinyinQueryDictionary {
        PinyinQueryDictionary::from_token_csv(include_str!("../sql/data/pinyin_token.csv"))
    }

    fn patterns(value: &str, mode: QueryMode) -> Vec<String> {
        pinyin_regex_phrase_patterns(value, mode, false, &dictionary())
    }

    #[test]
    fn modes_are_explicit_and_case_sensitive() {
        assert_eq!(parse_mode("full"), Ok(QueryMode::Full));
        assert_eq!(parse_mode("initials"), Ok(QueryMode::Initials));
        assert_eq!(parse_mode("autocomplete"), Ok(QueryMode::Autocomplete));
        assert_eq!(parse_mode("auto"), Ok(QueryMode::Auto));
        for invalid in ["", "compat", "Full", " full", "prefix", "Auto", " auto"] {
            assert!(parse_mode(invalid).is_err());
        }
    }

    #[test]
    fn auto_keeps_a_terminal_prefix_ambiguous_even_if_it_is_a_full_syllable() {
        for value in ["xi a", "xi'a", "xi\u{2019}a", "XI A"] {
            assert_eq!(patterns(value, QueryMode::Auto), ["xi", "a.*"], "{value}");
        }
        for value in ["xi an", "xi'an", "xi an   ", "xi1an"] {
            assert_eq!(patterns(value, QueryMode::Auto), ["xi", "an.*"], "{value}");
        }
        assert_eq!(patterns("xi ang", QueryMode::Auto), ["xi", "ang"]);
        assert_eq!(patterns("wu han", QueryMode::Auto), ["wu", "han.*"]);
        assert_eq!(patterns("wu hang", QueryMode::Auto), ["wu", "hang"]);
        assert_eq!(patterns("ni hao", QueryMode::Auto), ["ni", "hao"]);
        assert_eq!(patterns("ni ni", QueryMode::Auto), ["ni", "ni.*"]);
        for prefix in ["a", "an", "xi", "xian", "lv", "n", "m", "zh"] {
            assert_eq!(patterns(prefix, QueryMode::Auto), [format!("{prefix}.*")]);
        }
        for syllable in ["ang", "hao", "lve", "hang"] {
            assert_eq!(patterns(syllable, QueryMode::Auto), [syllable]);
        }
    }

    #[test]
    fn auto_preserves_whole_final_prefixes_and_full_leading_syllables() {
        for (value, expected) in [
            ("wu h", ["wu", "h.*"]),
            ("wuh", ["wu", "h.*"]),
            ("wu zh", ["wu", "zh.*"]),
            ("ni yon", ["ni", "yon.*"]),
            ("niyon", ["ni", "yon.*"]),
            ("ni lon", ["ni", "lon.*"]),
        ] {
            assert_eq!(patterns(value, QueryMode::Auto), expected, "{value}");
        }
        let dictionary = dictionary();
        for syllable in dictionary.trie.collect_all() {
            for end in 1..=syllable.len() {
                let token = &syllable[..end];
                let expected =
                    if dictionary.is_proper_prefix(token) || !dictionary.is_syllable(token) {
                        format!("{token}.*")
                    } else {
                        token.to_string()
                    };
                assert_eq!(
                    pinyin_regex_phrase_patterns(token, QueryMode::Auto, false, &dictionary),
                    [expected],
                    "prefix {token} of {syllable}"
                );
            }
        }
    }

    #[test]
    fn auto_falls_back_to_the_legacy_initial_and_mixed_tokenizer() {
        for value in ["whh", "WHH", "w h h"] {
            assert_eq!(patterns(value, QueryMode::Auto), ["w.*", "h.*", "h.*"]);
        }
        assert_eq!(
            patterns("zh ch sh", QueryMode::Auto),
            ["zh.*", "ch.*", "sh.*"]
        );
        assert_eq!(
            patterns("ni whh", QueryMode::Auto),
            ["ni.*", "w.*", "h.*", "h.*"]
        );
        assert_eq!(patterns("h wu", QueryMode::Auto), ["h.*", "wu.*"]);
        assert_eq!(patterns("h\u{00a0}wu", QueryMode::Auto), ["h.*", "wu.*"]);
        assert_eq!(patterns("v", QueryMode::Auto), ["v.*"]);
    }

    #[test]
    fn auto_does_not_mistake_leading_bare_mn_for_confident_syllables() {
        for value in ["nh", "n h", "NH", "n'h"] {
            assert_eq!(patterns(value, QueryMode::Auto), ["n.*", "h.*"], "{value}");
        }
        assert_eq!(patterns("m n", QueryMode::Auto), ["m.*", "n.*"]);
        assert_eq!(patterns("mn", QueryMode::Auto), ["m.*", "n.*"]);
        assert_eq!(patterns("n ni", QueryMode::Auto), ["n.*", "ni.*"]);
        assert_eq!(patterns("n1 h", QueryMode::Auto), ["n", "h.*"]);
        assert_eq!(patterns("n3ni hao", QueryMode::Auto), ["n", "ni", "hao"]);
        assert_eq!(patterns("\u{0144} h", QueryMode::Auto), ["n", "h.*"]);
        assert_eq!(patterns("m2 n", QueryMode::Auto), ["m", "n.*"]);
        assert_eq!(patterns("m\u{0304} n", QueryMode::Auto), ["m", "n.*"]);
        // The numeric boundary certifies ni, not the earlier bare n in the same chunk.
        assert_eq!(
            patterns("nni3 hao", QueryMode::Auto),
            ["n.*", "ni.*", "hao.*"]
        );
    }

    #[test]
    fn auto_preserves_vowel_initial_sequences_without_explicit_completion() {
        for (value, expected) in [
            ("a h", vec!["a.*", "h.*"]),
            ("e o", vec!["e.*", "o.*"]),
            ("o y", vec!["o.*", "y.*"]),
            ("a e o", vec!["a.*", "e.*", "o.*"]),
            ("aeo", vec!["a.*", "e.*", "o.*"]),
            ("a'e'o", vec!["a.*", "e.*", "o.*"]),
        ] {
            assert_eq!(patterns(value, QueryMode::Auto), expected, "{value}");
        }
        assert_eq!(patterns("a1 h", QueryMode::Auto), ["a", "h.*"]);
        assert_eq!(patterns("\u{0101} h", QueryMode::Auto), ["a", "h.*"]);
        assert_eq!(patterns("a e1", QueryMode::Auto), ["a", "e"]);
        assert_eq!(patterns("a", QueryMode::Auto), ["a.*"]);
    }

    #[test]
    fn auto_uses_valid_terminal_tones_as_completion_not_as_new_boundaries() {
        for value in ["xi1an1", "xi an1", "x\u{012b} \u{0101}n"] {
            assert_eq!(patterns(value, QueryMode::Auto), ["xi", "an"], "{value}");
        }
        assert_eq!(patterns("x\u{012b} an", QueryMode::Auto), ["xi", "an.*"]);
        assert_eq!(patterns("x\u{012b}an", QueryMode::Auto), ["xian"]);
        assert_eq!(patterns("n\u{01d0}han", QueryMode::Auto), ["ni", "han.*"]);
        assert_eq!(
            patterns("n\u{01d0}h\u{0101}n", QueryMode::Auto),
            ["ni", "han"]
        );
        assert_eq!(patterns("n\u{01d0}yon", QueryMode::Auto), ["ni", "yon.*"]);
        assert_eq!(
            patterns("n\u{01d0}y\u{00f3}n", QueryMode::Auto),
            ["ni", "yon.*"]
        );
        assert_eq!(patterns("ni3 h", QueryMode::Auto), ["ni", "h.*"]);
        assert_eq!(patterns("\u{1e3f} \u{0144}", QueryMode::Auto), ["m", "n"]);
        for value in [
            "zh3",
            "wu zh3",
            "v3",
            "h\u{01ce}\u{00f3}",
            "ch\u{016b}\u{00e1}",
        ] {
            assert!(patterns(value, QueryMode::Auto).is_empty(), "{value}");
        }
    }

    #[test]
    fn auto_normalizes_umlaut_and_generated_fields_keep_legacy_patterns() {
        for value in ["lv", "l\u{00fc}", "lu\u{0308}", "lu:"] {
            assert_eq!(patterns(value, QueryMode::Auto), ["lv.*"], "{value}");
        }
        for value in ["l\u{01dc}", "lv4", "LU:4"] {
            assert_eq!(patterns(value, QueryMode::Auto), ["lv"], "{value}");
        }
        for (value, expected) in [
            ("xi a", vec![r".*\|xi.*", r".*\|a.*"]),
            ("xi ang", vec![r".*\|xi.*", r".*\|ang.*"]),
            ("whh", vec![r".*\|w.*", r".*\|h.*", r".*\|h.*"]),
            (
                "L\u{00dc}4 XI'AN",
                vec![r".*\|lv.*", r".*\|xi.*", r".*\|an.*"],
            ),
        ] {
            assert_eq!(
                pinyin_regex_phrase_patterns(value, QueryMode::Auto, true, &dictionary()),
                expected,
                "{value}"
            );
        }
    }

    #[test]
    fn auto_membership_and_prefix_ambiguity_use_the_same_dictionary() {
        let dictionary = PinyinQueryDictionary::from_token_csv("an,1\nang,1\na,3\nzh,2\n");
        assert_eq!(
            pinyin_regex_phrase_patterns("an ang", QueryMode::Auto, false, &dictionary),
            ["an", "ang"]
        );
        assert_eq!(
            pinyin_regex_phrase_patterns("an an", QueryMode::Auto, false, &dictionary),
            ["an", "an.*"]
        );
        assert_eq!(
            pinyin_regex_phrase_patterns("an zh", QueryMode::Auto, false, &dictionary),
            ["an.*", "zh.*"]
        );
    }

    #[test]
    fn auto_bounds_apply_to_compatibility_and_generated_fallback() {
        let dictionary = dictionary();
        for generated in [false, true] {
            assert_eq!(
                pinyin_regex_phrase_patterns(
                    &"b".repeat(MAX_OUTPUT_TOKENS),
                    QueryMode::Auto,
                    generated,
                    &dictionary
                )
                .len(),
                MAX_OUTPUT_TOKENS
            );
            assert!(
                pinyin_regex_phrase_patterns(
                    &"b".repeat(MAX_OUTPUT_TOKENS + 1),
                    QueryMode::Auto,
                    generated,
                    &dictionary
                )
                .is_empty()
            );
            let valid = format!("{}ni", " ".repeat(MAX_INPUT_SCALARS - 2));
            assert_eq!(
                pinyin_regex_phrase_patterns(&valid, QueryMode::Auto, generated, &dictionary).len(),
                1
            );
            assert!(
                pinyin_regex_phrase_patterns(
                    &format!(" {valid}"),
                    QueryMode::Auto,
                    generated,
                    &dictionary
                )
                .is_empty()
            );
        }
    }

    #[test]
    fn full_inventory_excludes_initials_and_includes_single_vowels_and_syllabic_mn() {
        let dictionary = PinyinQueryDictionary::from_token_csv(
            "an,1\na,3\nzh,2\nb,2\nm,2\nn,2\nan,1\ninvalid!,1\nx,4\n",
        );
        assert_eq!(
            pinyin_regex_phrase_patterns("a an m n", QueryMode::Full, false, &dictionary),
            ["a", "an", "m", "n"]
        );
        for invalid in ["zh", "b", "x", "invalid"] {
            assert!(
                pinyin_regex_phrase_patterns(invalid, QueryMode::Full, false, &dictionary)
                    .is_empty()
            );
        }
    }

    #[test]
    fn normalizes_umlaut_tones_case_and_numeric_boundaries() {
        for value in [
            "lv lve",
            "LV LVE",
            "l\u{00fc} l\u{00fc}e",
            "lu\u{0308} lu\u{0308}e",
            "lu: lu:e",
            "l\u{01dc} l\u{00fc}\u{0300}e",
            "lv4lve4",
            "LU:4LU:E0",
        ] {
            assert_eq!(patterns(value, QueryMode::Full), ["lv", "lve"], "{value}");
        }
        assert_eq!(
            patterns("n\u{01d0} h\u{01ce}o", QueryMode::Full),
            ["ni", "hao"]
        );
        assert_eq!(patterns("NI3HAO5", QueryMode::Full), ["ni", "hao"]);
        assert_eq!(patterns("ni0hao1", QueryMode::Full), ["ni", "hao"]);
    }

    #[test]
    fn explicit_boundaries_override_joined_greedy_ambiguity() {
        assert_eq!(patterns("xian", QueryMode::Full), ["xian"]);
        for value in ["xi an", "xi'an", "xi\u{2018}an", "xi\u{2019}an", "xi1an1"] {
            assert_eq!(patterns(value, QueryMode::Full), ["xi", "an"]);
        }
        assert_eq!(patterns("xingan", QueryMode::Full), ["xing", "an"]);
        assert_eq!(patterns("xin gan", QueryMode::Full), ["xin", "gan"]);
    }

    #[test]
    fn recovery_prefers_longest_viable_syllables_within_the_remaining_budget() {
        let dictionary = PinyinQueryDictionary::from_token_csv(
            "abcdef,1\nabcd,1\nabc,1\ndefg,1\ne,3\nfg,1\na,3\n",
        );
        let parse =
            |value: &str| pinyin_regex_phrase_patterns(value, QueryMode::Full, false, &dictionary);

        assert_eq!(parse("abcdefg"), ["abcd", "e", "fg"]);

        let leading = "a ".repeat(MAX_OUTPUT_TOKENS - 2);
        let limited = parse(&format!("{leading}abcdefg"));
        assert_eq!(limited.len(), MAX_OUTPUT_TOKENS);
        assert_eq!(&limited[MAX_OUTPUT_TOKENS - 2..], ["abc", "defg"]);
        assert!(parse(&format!("a {leading}abcdefg")).is_empty());
    }

    #[test]
    fn full_rejects_unfinished_initials_instead_of_falling_back() {
        for value in ["whh", "wuh", "zh", "wu h", "an g", "v"] {
            assert!(patterns(value, QueryMode::Full).is_empty(), "{value}");
        }
        assert_eq!(
            patterns("an ang lv lve", QueryMode::Full),
            ["an", "ang", "lv", "lve"]
        );
    }

    #[test]
    fn autocomplete_expands_only_the_last_token() {
        assert_eq!(patterns("wuhan", QueryMode::Autocomplete), ["wu", "han.*"]);
        assert_eq!(patterns("wu h", QueryMode::Autocomplete), ["wu", "h.*"]);
        assert_eq!(patterns("wuh", QueryMode::Autocomplete), ["wu", "h.*"]);
        assert_eq!(patterns("wu zh", QueryMode::Autocomplete), ["wu", "zh.*"]);
        assert_eq!(patterns("an", QueryMode::Autocomplete), ["an.*"]);
        assert_eq!(patterns("lv", QueryMode::Autocomplete), ["lv.*"]);
        assert_eq!(
            patterns("wu han   ", QueryMode::Autocomplete),
            ["wu", "han.*"]
        );
        assert_eq!(patterns("xi'an", QueryMode::Autocomplete), ["xi", "an.*"]);
        for value in ["whh", "h wu", "wu zh3", "zh3", "q7"] {
            assert!(
                patterns(value, QueryMode::Autocomplete).is_empty(),
                "{value}"
            );
        }
    }

    #[test]
    fn autocomplete_keeps_every_valid_final_syllable_prefix_whole() {
        let dictionary = dictionary();
        for syllable in dictionary.trie.collect_all() {
            for end in 1..=syllable.len() {
                let prefix = &syllable[..end];
                assert_eq!(
                    pinyin_regex_phrase_patterns(
                        prefix,
                        QueryMode::Autocomplete,
                        false,
                        &dictionary
                    ),
                    [format!("{prefix}.*")],
                    "prefix {prefix} of {syllable}"
                );
                assert_eq!(
                    pinyin_regex_phrase_patterns(
                        prefix,
                        QueryMode::Autocomplete,
                        true,
                        &dictionary
                    ),
                    [format!(r"({prefix}.*|.*\|{prefix}[^|]*\|.*)")],
                    "generated prefix {prefix} of {syllable}"
                );
            }
        }
        for value in ["ni yon", "niyon"] {
            assert_eq!(patterns(value, QueryMode::Autocomplete), ["ni", "yon.*"]);
        }
        for value in ["ni lon", "nilon"] {
            assert_eq!(patterns(value, QueryMode::Autocomplete), ["ni", "lon.*"]);
        }
    }

    #[test]
    fn initials_split_compact_input_and_keep_explicit_digraph_chunks() {
        assert_eq!(patterns("whh", QueryMode::Initials), ["w.*", "h.*", "h.*"]);
        assert_eq!(patterns("WHH", QueryMode::Initials), ["w.*", "h.*", "h.*"]);
        assert_eq!(
            patterns("zh ch sh", QueryMode::Initials),
            ["zh.*", "ch.*", "sh.*"]
        );
        assert_eq!(
            patterns("zhchsh", QueryMode::Initials),
            ["z.*", "h.*", "c.*", "h.*", "s.*", "h.*"]
        );
        assert_eq!(
            patterns("zh'c s", QueryMode::Initials),
            ["zh.*", "c.*", "s.*"]
        );
        for invalid in ["v", "u", "i", "zh3"] {
            assert!(
                patterns(invalid, QueryMode::Initials).is_empty(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn supports_syllabic_mn_without_treating_a_consonant_tone_as_a_vowel() {
        assert_eq!(patterns("m n", QueryMode::Full), ["m", "n"]);
        assert_eq!(patterns("\u{1e3f} \u{0144}", QueryMode::Full), ["m", "n"]);
        assert_eq!(patterns("m\u{0304} n\u{030c}", QueryMode::Full), ["m", "n"]);
        assert_eq!(patterns("m2 n3", QueryMode::Full), ["m", "n"]);
        assert_eq!(patterns("m\u{0301}", QueryMode::Initials), ["m.*"]);
        for invalid in ["m\u{0301}ma", "n\u{0301}i", "b\u{0301}"] {
            assert!(patterns(invalid, QueryMode::Full).is_empty(), "{invalid}");
        }
    }

    #[test]
    fn generated_exact_patterns_match_plain_terms_and_bounded_pipe_alternatives() {
        assert_eq!(
            pinyin_regex_phrase_patterns("an lv", QueryMode::Full, true, &dictionary()),
            [r"(an|.*\|an\|.*)", r"(lv|.*\|lv\|.*)"]
        );
        assert_eq!(
            pinyin_regex_phrase_patterns("an lv", QueryMode::Autocomplete, true, &dictionary()),
            [r"(an|.*\|an\|.*)", r"(lv.*|.*\|lv[^|]*\|.*)"]
        );
        assert_eq!(
            pinyin_regex_phrase_patterns("whh", QueryMode::Initials, true, &dictionary()),
            [
                r"(w.*|.*\|w[^|]*\|.*)",
                r"(h.*|.*\|h[^|]*\|.*)",
                r"(h.*|.*\|h[^|]*\|.*)"
            ]
        );
    }

    #[test]
    fn refuses_unsupported_characters_and_malformed_marks_without_silent_loss() {
        for value in [
            "\u{4f60}\u{597d}",
            "ni-hao",
            "ni_hao",
            "ni.hao",
            "ni/hao",
            "ni,hao",
            "ni6",
            "ni9",
            "3ni",
            "ni33",
            "ni3 3",
            "ni\u{0302}",
            "\u{0301}ni",
            "n\u{01d0}\u{0301}",
            "a\u{0308}",
            "u\u{0308}\u{0308}",
            "lu::",
            "lv:",
            "lu\u{0308}:",
            "l\u{00fc}:e",
            "lu\u{0301}:",
            "ni\0hao",
        ] {
            for mode in [
                QueryMode::Full,
                QueryMode::Initials,
                QueryMode::Autocomplete,
                QueryMode::Auto,
            ] {
                assert!(patterns(value, mode).is_empty(), "{value:?} {mode:?}");
            }
        }
    }

    #[test]
    fn numeric_tone_cannot_repeat_a_tone_in_the_last_syllable() {
        for value in ["n\u{01d0}3", "h\u{01ce}o3", "l\u{01dc}4"] {
            for mode in [
                QueryMode::Full,
                QueryMode::Initials,
                QueryMode::Autocomplete,
                QueryMode::Auto,
            ] {
                assert!(patterns(value, mode).is_empty(), "{value} {mode:?}");
            }
        }
        assert_eq!(patterns("n\u{01d0}hao3", QueryMode::Full), ["ni", "hao"]);
        assert_eq!(
            patterns("n\u{01d0}hao3", QueryMode::Autocomplete),
            ["ni", "hao.*"]
        );
    }

    #[test]
    fn tone_limit_applies_per_syllable_including_the_final_autocomplete_prefix() {
        for value in ["h\u{01ce}\u{00f3}", "\u{0101}\u{00ed}"] {
            for mode in [
                QueryMode::Full,
                QueryMode::Initials,
                QueryMode::Autocomplete,
                QueryMode::Auto,
            ] {
                assert!(patterns(value, mode).is_empty(), "{value} {mode:?}");
            }
        }
        assert_eq!(
            patterns("n\u{01d0}h\u{01ce}o", QueryMode::Full),
            ["ni", "hao"]
        );
        assert_eq!(
            patterns("n\u{01d0}h\u{01ce}o", QueryMode::Autocomplete),
            ["ni", "hao.*"]
        );
        assert_eq!(
            patterns("h\u{01ce}om\u{01ce}", QueryMode::Full),
            ["hao", "ma"]
        );
        assert_eq!(
            patterns("h\u{01ce}om\u{01ce}", QueryMode::Initials),
            ["h.*", "a.*", "o.*", "m.*", "a.*"]
        );

        let dictionary = PinyinQueryDictionary::from_token_csv("chuang,1\na,3\n");
        assert!(
            pinyin_regex_phrase_patterns(
                "ch\u{016b}\u{00e1}",
                QueryMode::Autocomplete,
                false,
                &dictionary,
            )
            .is_empty()
        );
        assert_eq!(
            pinyin_regex_phrase_patterns("ch\u{016b}", QueryMode::Autocomplete, false, &dictionary,),
            ["chu.*"]
        );
    }

    #[test]
    fn whitespace_and_apostrophes_are_explicit_unicode_boundaries() {
        for whitespace in [
            '\t', '\n', '\r', '\u{000b}', '\u{000c}', ' ', '\u{0085}', '\u{00a0}', '\u{1680}',
            '\u{2000}', '\u{200a}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}',
        ] {
            assert_eq!(
                patterns(&format!("xi{whitespace}an"), QueryMode::Full),
                ["xi", "an"]
            );
        }
        for empty in ["", "  \t\n", "'\u{2018}\u{2019}"] {
            assert!(patterns(empty, QueryMode::Full).is_empty());
        }
    }

    #[test]
    fn input_limit_counts_original_unicode_scalars_not_normalized_bytes() {
        let valid = format!("{}ni", " ".repeat(MAX_INPUT_SCALARS - 2));
        assert_eq!(patterns(&valid, QueryMode::Full), ["ni"]);
        let invalid = format!(" {valid}");
        assert!(patterns(&invalid, QueryMode::Full).is_empty());

        let composed = format!("{}l\u{00fc}", " ".repeat(MAX_INPUT_SCALARS - 2));
        assert_eq!(patterns(&composed, QueryMode::Full), ["lv"]);
        let decomposed = format!("{}lu\u{0308}", " ".repeat(MAX_INPUT_SCALARS - 3));
        assert_eq!(patterns(&decomposed, QueryMode::Full), ["lv"]);
    }

    #[test]
    fn output_limit_is_all_or_nothing_in_every_mode() {
        for mode in [
            QueryMode::Full,
            QueryMode::Initials,
            QueryMode::Autocomplete,
            QueryMode::Auto,
        ] {
            assert_eq!(
                patterns(&"a".repeat(MAX_OUTPUT_TOKENS), mode).len(),
                MAX_OUTPUT_TOKENS
            );
            assert!(patterns(&"a".repeat(MAX_OUTPUT_TOKENS + 1), mode).is_empty());
        }
        assert_eq!(
            patterns(&"a1".repeat(MAX_OUTPUT_TOKENS), QueryMode::Full).len(),
            MAX_OUTPUT_TOKENS
        );
        assert!(patterns(&"a1".repeat(MAX_OUTPUT_TOKENS + 1), QueryMode::Full).is_empty());
    }

    #[test]
    fn auto_rejects_incomplete_non_final_toned_chunks_and_keeps_final_toned_prefixes() {
        assert!(patterns("w\u{00fa}h whh", QueryMode::Auto).is_empty());
        assert!(patterns("w\u{00fa}h h\u{01ce}o", QueryMode::Auto).is_empty());
        assert_eq!(
            patterns("whh w\u{00fa}h", QueryMode::Auto),
            ["w.*", "h.*", "h.*", "wu", "h.*"]
        );
        assert_eq!(
            patterns("mni1 whh", QueryMode::Auto),
            ["m.*", "ni.*", "w.*", "h.*", "h.*"]
        );
        assert_eq!(
            pinyin_regex_phrase_patterns("mni1", QueryMode::Auto, true, &dictionary()),
            [r".*\|m.*", r".*\|ni.*"]
        );
    }
}
