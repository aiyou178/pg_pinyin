use unicode_normalization::UnicodeNormalization;

#[inline]
fn is_vowel(byte: u8) -> bool {
    matches!(byte, b'a' | b'e' | b'i' | b'o' | b'u' | b'y')
}

#[inline]
fn is_double(bytes: &[u8]) -> bool {
    if bytes.len() < 2 {
        return false;
    }
    let a = bytes[bytes.len() - 2];
    let b = bytes[bytes.len() - 1];
    a == b
        && matches!(
            a,
            b'b' | b'd' | b'f' | b'g' | b'm' | b'n' | b'p' | b'r' | b't'
        )
}

#[inline]
fn is_li_ending(byte: u8) -> bool {
    matches!(
        byte,
        b'c' | b'd' | b'e' | b'g' | b'h' | b'k' | b'm' | b'n' | b'r' | b't'
    )
}

#[inline]
fn has_vowel(bytes: &[u8]) -> bool {
    bytes.iter().any(|&byte| is_vowel(byte))
}

fn ends_with_short_syllable(bytes: &[u8]) -> bool {
    let len = bytes.len();
    if len == 2 {
        return is_vowel(bytes[0]) && !is_vowel(bytes[1]);
    }
    if len >= 3 {
        let c1 = bytes[len - 3];
        let v = bytes[len - 2];
        let c2 = bytes[len - 1];
        return !is_vowel(c1) && is_vowel(v) && !is_vowel(c2) && !matches!(c2, b'w' | b'x' | b'Y');
    }
    false
}

#[inline]
fn is_short_word(bytes: &[u8], r1: usize) -> bool {
    r1 >= bytes.len() && ends_with_short_syllable(bytes)
}

fn find_region(bytes: &[u8], start: usize) -> usize {
    let mut idx = start;
    while idx < bytes.len() && !is_vowel(bytes[idx]) {
        idx += 1;
    }
    while idx < bytes.len() && is_vowel(bytes[idx]) {
        idx += 1;
    }
    if idx < bytes.len() {
        idx + 1
    } else {
        bytes.len()
    }
}

fn compute_r1_r2(bytes: &[u8]) -> (usize, usize) {
    let r1 = if bytes.starts_with(b"gener") {
        5
    } else if bytes.starts_with(b"commun") {
        6
    } else if bytes.starts_with(b"arsen") {
        5
    } else {
        find_region(bytes, 0)
    };
    let r2 = find_region(bytes, r1);
    (r1, r2)
}

fn strip_suffix_ci<'a>(word: &'a [u8], suffix: &[u8]) -> Option<&'a [u8]> {
    word.strip_suffix(suffix)
}

/// Snowball English (Porter2) stemmer for a single normalized ASCII word.
pub fn porter2_stem(input: &str) -> String {
    let trimmed = input.trim_start_matches('\'');
    if trimmed.len() <= 2
        || !trimmed
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'\'')
    {
        return trimmed.to_string();
    }

    match trimmed {
        "skis" => return "ski".to_string(),
        "skies" => return "sky".to_string(),
        "dying" => return "die".to_string(),
        "lying" => return "lie".to_string(),
        "tying" => return "tie".to_string(),
        "idly" => return "idl".to_string(),
        "gently" => return "gentl".to_string(),
        "ugly" => return "ugli".to_string(),
        "early" => return "earli".to_string(),
        "only" => return "onli".to_string(),
        "singly" => return "singl".to_string(),
        "sky" | "news" | "howe" | "atlas" | "cosmos" | "bias" | "andes" => {
            return trimmed.to_string();
        }
        _ => {}
    }

    let mut word = trimmed.as_bytes().to_vec();

    // Mark initial 'y' and post-vowel 'y' as consonant 'Y'.
    if !word.is_empty() && word[0] == b'y' {
        word[0] = b'Y';
    }
    for idx in 1..word.len() {
        if word[idx] == b'y' && is_vowel(word[idx - 1]) {
            word[idx] = b'Y';
        }
    }

    let (r1, r2) = compute_r1_r2(&word);

    // Step 0: remove possessive/trailing apostrophe forms.
    if word.ends_with(b"'s'") {
        word.truncate(word.len() - 3);
    } else if word.ends_with(b"'s") {
        word.truncate(word.len() - 2);
    } else if word.ends_with(b"'") {
        word.truncate(word.len() - 1);
    }

    // Step 1a
    if word.ends_with(b"sses") {
        word.truncate(word.len() - 2);
    } else if word.ends_with(b"ied") || word.ends_with(b"ies") {
        let stem_len = word.len() - 3;
        word.truncate(stem_len);
        if stem_len > 1 {
            word.push(b'i');
        } else {
            word.extend_from_slice(b"ie");
        }
    } else if word.ends_with(b"us") || word.ends_with(b"ss") {
        // Leave unchanged.
    } else if word.ends_with(b"s") && word.len() >= 3 && has_vowel(&word[..word.len() - 2]) {
        word.pop();
    }

    // Post-Step-1a invariants.
    match word.as_slice() {
        b"inning" | b"outing" | b"canning" | b"herring" | b"earring" | b"proceed" | b"exceed"
        | b"succeed" => {
            return String::from_utf8(word).expect("ASCII word");
        }
        _ => {}
    }

    // Step 1b
    if let Some(stem) = strip_suffix_ci(&word, b"eedly") {
        let stem_len = stem.len();
        if stem_len >= r1 {
            word.truncate(stem_len);
            word.extend_from_slice(b"ee");
        }
    } else if let Some(stem) = strip_suffix_ci(&word, b"eed") {
        let stem_len = stem.len();
        if stem_len >= r1 {
            word.truncate(stem_len);
            word.extend_from_slice(b"ee");
        }
    } else {
        let matched_len = if word.ends_with(b"ingly") {
            Some(5)
        } else if word.ends_with(b"edly") {
            Some(4)
        } else if word.ends_with(b"ing") {
            Some(3)
        } else if word.ends_with(b"ed") {
            Some(2)
        } else {
            None
        };
        if let Some(suffix_len) = matched_len {
            let stem_len = word.len() - suffix_len;
            if has_vowel(&word[..stem_len]) {
                word.truncate(stem_len);
                if word.ends_with(b"at") || word.ends_with(b"bl") || word.ends_with(b"iz") {
                    word.push(b'e');
                } else if is_double(&word) {
                    word.pop();
                } else if is_short_word(&word, r1) {
                    word.push(b'e');
                }
            }
        }
    }

    // Step 1c
    if word.len() > 2 && matches!(word.last(), Some(b'y' | b'Y')) && !is_vowel(word[word.len() - 2])
    {
        let last = word.len() - 1;
        word[last] = b'i';
    }

    // Step 2 (ordered longest-first for matching).
    const STEP2: [(&[u8], &[u8]); 24] = [
        (b"ational", b"ate"),
        (b"ization", b"ize"),
        (b"iveness", b"ive"),
        (b"fulness", b"ful"),
        (b"ousness", b"ous"),
        (b"tional", b"tion"),
        (b"biliti", b"ble"),
        (b"lessli", b"less"),
        (b"entli", b"ent"),
        (b"ation", b"ate"),
        (b"alism", b"al"),
        (b"aliti", b"al"),
        (b"ousli", b"ous"),
        (b"iviti", b"ive"),
        (b"fulli", b"ful"),
        (b"enci", b"ence"),
        (b"anci", b"ance"),
        (b"abli", b"able"),
        (b"izer", b"ize"),
        (b"ator", b"ate"),
        (b"alli", b"al"),
        (b"bli", b"ble"),
        (b"ogi", b"og"),
        (b"li", b""),
    ];
    for &(suffix, replacement) in &STEP2 {
        if word.ends_with(suffix) {
            let stem_len = word.len() - suffix.len();
            if stem_len >= r1 {
                if suffix == b"ogi" {
                    if stem_len > 0 && word[stem_len - 1] == b'l' {
                        word.truncate(stem_len);
                        word.extend_from_slice(replacement);
                    }
                } else if suffix == b"li" {
                    if stem_len > 0 && is_li_ending(word[stem_len - 1]) {
                        word.truncate(stem_len);
                    }
                } else {
                    word.truncate(stem_len);
                    word.extend_from_slice(replacement);
                }
            }
            break;
        }
    }

    // Step 3 (longest-first).
    const STEP3: [(&[u8], &[u8], bool); 9] = [
        (b"ational", b"ate", false),
        (b"tional", b"tion", false),
        (b"alize", b"al", false),
        (b"icate", b"ic", false),
        (b"iciti", b"ic", false),
        (b"ative", b"", true),
        (b"ical", b"ic", false),
        (b"ness", b"", false),
        (b"ful", b"", false),
    ];
    for &(suffix, replacement, require_r2) in &STEP3 {
        if word.ends_with(suffix) {
            let stem_len = word.len() - suffix.len();
            let region = if require_r2 { r2 } else { r1 };
            if stem_len >= region {
                word.truncate(stem_len);
                word.extend_from_slice(replacement);
            }
            break;
        }
    }

    // Step 4 (longest-first; all require R2).
    const STEP4: [&[u8]; 18] = [
        b"ement", b"ance", b"ence", b"able", b"ible", b"ment", b"ant", b"ent", b"ism", b"ate",
        b"iti", b"ous", b"ive", b"ize", b"ion", b"al", b"er", b"ic",
    ];
    for &suffix in &STEP4 {
        if word.ends_with(suffix) {
            let stem_len = word.len() - suffix.len();
            if stem_len >= r2 {
                if suffix == b"ion" {
                    if stem_len > 0 && matches!(word[stem_len - 1], b's' | b't') {
                        word.truncate(stem_len);
                    }
                } else {
                    word.truncate(stem_len);
                }
            }
            break;
        }
    }

    // Step 5
    if word.ends_with(b"e") {
        let stem_len = word.len() - 1;
        if stem_len >= r2 || (stem_len >= r1 && !ends_with_short_syllable(&word[..stem_len])) {
            word.pop();
        }
    } else if word.ends_with(b"l")
        && word.len() >= 2
        && word.len() - 1 >= r2
        && word[word.len() - 2] == b'l'
    {
        word.pop();
    }

    // Restore marked 'Y' -> 'y'.
    for byte in &mut word {
        if *byte == b'Y' {
            *byte = b'y';
        }
    }

    String::from_utf8(word).expect("ASCII word")
}

#[inline]
pub fn is_apostrophe(ch: char) -> bool {
    matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{FF07}')
}

#[inline]
pub fn is_combining_diacritic(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0xFE20..=0xFE2F
    )
}

/// Fold fullwidth ASCII, Latin diacritics, and common Latin ligatures into ASCII lowercase.
pub fn fold_latin_char(ch: char, out: &mut String) -> bool {
    if ch.is_ascii_alphanumeric() {
        out.push(ch.to_ascii_lowercase());
        return true;
    }
    let code = ch as u32;
    // Fullwidth digits and Latin letters.
    match code {
        0xFF10..=0xFF19 => {
            out.push(((code - 0xFF10) as u8 + b'0') as char);
            return true;
        }
        0xFF21..=0xFF3A => {
            out.push(((code - 0xFF21) as u8 + b'a') as char);
            return true;
        }
        0xFF41..=0xFF5A => {
            out.push(((code - 0xFF41) as u8 + b'a') as char);
            return true;
        }
        _ => {}
    }
    match ch {
        'ß' | 'ẞ' => {
            out.push_str("ss");
            return true;
        }
        'æ' | 'Æ' => {
            out.push_str("ae");
            return true;
        }
        'œ' | 'Œ' => {
            out.push_str("oe");
            return true;
        }
        'ø' | 'Ø' => {
            out.push('o');
            return true;
        }
        'đ' | 'Đ' | 'ð' | 'Ð' => {
            out.push('d');
            return true;
        }
        'ł' | 'Ł' => {
            out.push('l');
            return true;
        }
        'þ' | 'Þ' => {
            out.push_str("th");
            return true;
        }
        'ı' => {
            out.push('i');
            return true;
        }
        _ => {}
    }
    if ch.is_alphabetic() {
        let mut pushed = false;
        for lower in ch.to_lowercase() {
            for decomposed in std::iter::once(lower).nfd() {
                if decomposed.is_ascii_alphabetic() {
                    out.push(decomposed.to_ascii_lowercase());
                    pushed = true;
                }
            }
        }
        return pushed;
    }
    false
}

#[inline]
pub fn is_latin_or_alnum_char(ch: char) -> bool {
    if ch.is_ascii_alphanumeric() {
        return true;
    }
    let code = ch as u32;
    if matches!(code, 0xFF10..=0xFF19 | 0xFF21..=0xFF3A | 0xFF41..=0xFF5A) {
        return true;
    }
    if matches!(
        ch,
        'ß' | 'ẞ'
            | 'æ'
            | 'Æ'
            | 'œ'
            | 'Œ'
            | 'ø'
            | 'Ø'
            | 'đ'
            | 'Đ'
            | 'ð'
            | 'Ð'
            | 'ł'
            | 'Ł'
            | 'þ'
            | 'Þ'
    ) {
        return true;
    }
    if (0x00C0..=0x024F).contains(&code) || (0x1E00..=0x1EFF).contains(&code) {
        return ch.is_alphabetic();
    }
    false
}

/// Normalize a single Latin/alphanumeric token (with optional possessives/diacritics/stemming).
pub fn normalize_english_token(raw: &str, stem: bool) -> String {
    let mut folded = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if is_apostrophe(ch) {
            folded.push('\'');
        } else {
            let _ = fold_latin_char(ch, &mut folded);
        }
    }

    let trimmed = folded.trim_matches('\'');
    if trimmed.is_empty() {
        return String::new();
    }

    // Strip English possessive suffix before deciding whether to stem.
    let base = if let Some(stem_part) = trimmed.strip_suffix("'s") {
        if !stem_part.is_empty() {
            stem_part
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    let clean = if base.contains('\'') {
        base.replace('\'', "")
    } else {
        base.to_string()
    };
    if clean.is_empty() {
        return String::new();
    }

    if stem && clean.len() >= 2 && clean.bytes().all(|byte| byte.is_ascii_lowercase()) {
        porter2_stem(&clean)
    } else {
        clean
    }
}

/// Public helper for `pinyin_english_stem(word)`: normalizes and stems a single English word.
pub fn stem_english_word(word: &str) -> String {
    normalize_english_token(word.trim(), true)
}

/// Normalize an English/mixed-punctuation string into whitespace-separated tokens.
pub fn normalize_english_text(input: &str, stem: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if !is_latin_or_alnum_char(ch) {
            continue;
        }
        let mut end = start + ch.len_utf8();
        while let Some(&(next_idx, next_ch)) = chars.peek() {
            if is_latin_or_alnum_char(next_ch) || is_combining_diacritic(next_ch) {
                end = next_idx + next_ch.len_utf8();
                chars.next();
            } else if is_apostrophe(next_ch) {
                // Include intra-word or trailing possessive apostrophes inside the token.
                let after_idx = next_idx + next_ch.len_utf8();
                let after_char = input[after_idx..].chars().next();
                if after_char.is_some_and(is_latin_or_alnum_char) {
                    end = after_idx;
                    chars.next();
                } else {
                    // Trailing possessive apostrophe (e.g. "users'")
                    chars.next();
                    break;
                }
            } else {
                break;
            }
        }
        let token = normalize_english_token(&input[start..end], stem);
        if !token.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&token);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porter2_canonical_vectors() {
        let cases = [
            ("consign", "consign"),
            ("consigned", "consign"),
            ("consigning", "consign"),
            ("consignment", "consign"),
            ("consist", "consist"),
            ("consisted", "consist"),
            ("consistency", "consist"),
            ("consistent", "consist"),
            ("consistently", "consist"),
            ("consisting", "consist"),
            ("consists", "consist"),
            ("consolation", "consol"),
            ("consolations", "consol"),
            ("consolatory", "consolatori"),
            ("console", "consol"),
            ("consoled", "consol"),
            ("consoles", "consol"),
            ("consolidate", "consolid"),
            ("consolidated", "consolid"),
            ("consolidating", "consolid"),
            ("consoling", "consol"),
            ("consolingly", "consol"),
            ("consols", "consol"),
            ("consonant", "conson"),
            ("running", "run"),
            ("databases", "databas"),
            ("searching", "search"),
            ("connected", "connect"),
            ("connections", "connect"),
            ("studies", "studi"),
            ("studying", "studi"),
            ("cries", "cri"),
            ("ties", "tie"),
            ("skis", "ski"),
            ("skies", "sky"),
            ("dying", "die"),
            ("lying", "lie"),
            ("tying", "tie"),
            ("gently", "gentl"),
            ("only", "onli"),
            ("news", "news"),
            ("atlas", "atlas"),
            ("cosmos", "cosmos"),
            ("inning", "inning"),
            ("proceed", "proceed"),
            ("exceed", "exceed"),
            ("succeed", "succeed"),
            ("generously", "generous"),
            ("communication", "communic"),
            ("arsenal", "arsenal"),
            ("agreed", "agre"),
            ("disabled", "disabl"),
            ("matting", "mat"),
            ("mating", "mate"),
            ("meeting", "meet"),
            ("milling", "mill"),
            ("messing", "mess"),
            ("meetings", "meet"),
            ("hoping", "hope"),
            ("hopping", "hop"),
            ("relational", "relat"),
            ("conditional", "condit"),
            ("rational", "ration"),
            ("valenci", "valenc"),
            ("hesitanci", "hesit"),
            ("digitizer", "digit"),
            ("conformabli", "conform"),
            ("radicalli", "radic"),
            ("differentli", "differ"),
            ("vileli", "vile"),
            ("analogousli", "analog"),
            ("vietnamization", "vietnam"),
            ("predication", "predic"),
            ("operator", "oper"),
            ("feudalism", "feudal"),
            ("decisiveness", "decis"),
            ("hopefulness", "hope"),
            ("callousness", "callous"),
            ("formaliti", "formal"),
            ("sensitiviti", "sensit"),
            ("sensibiliti", "sensibl"),
            ("triplicate", "triplic"),
            ("formative", "format"),
            ("formalize", "formal"),
            ("electriciti", "electr"),
            ("electrical", "electr"),
            ("hopeful", "hope"),
            ("goodness", "good"),
            ("revival", "reviv"),
            ("allowance", "allow"),
            ("inference", "infer"),
            ("airliner", "airlin"),
            ("gyroscopic", "gyroscop"),
            ("adjustable", "adjust"),
            ("defensible", "defens"),
            ("irritant", "irrit"),
            ("replacement", "replac"),
            ("adjustment", "adjust"),
            ("dependent", "depend"),
            ("adoption", "adopt"),
            ("communism", "communism"),
            ("activate", "activ"),
            ("angulariti", "angular"),
            ("homologous", "homolog"),
            ("effective", "effect"),
            ("bowdlerize", "bowdler"),
            ("probate", "probat"),
            ("rate", "rate"),
            ("cease", "ceas"),
            ("controll", "control"),
            ("roll", "roll"),
        ];
        for (word, expected) in cases {
            assert_eq!(porter2_stem(word), expected, "word={word}");
        }
    }

    #[test]
    fn normalizes_diacritics_fullwidth_and_possessives() {
        assert_eq!(
            normalize_english_text("PostgreSQL's Café naïve résumé ＡＢＣ123 running!", true),
            "postgresql cafe naiv resum abc123 run"
        );
        assert_eq!(
            normalize_english_text("PostgreSQL’s Café naïve résumé ＡＢＣ123 running!", false),
            "postgresql cafe naive resume abc123 running"
        );
        assert_eq!(
            normalize_english_text("real-time full_text UTF-8 Straße", true),
            "real time full text utf 8 strass"
        );
        assert_eq!(stem_english_word("Databases"), "databas");
        assert_eq!(stem_english_word("User's"), "user");
        assert_eq!(
            normalize_english_text("Cafe\u{0301}'s nai\u{0308}ve re\u{0301}sume\u{0301}s", true),
            "cafe naiv resum"
        );
        assert_eq!(
            normalize_english_text(
                "Cafe\u{0301}'s nai\u{0308}ve re\u{0301}sume\u{0301}s",
                false
            ),
            "cafe naive resumes"
        );
        assert_eq!(
            normalize_english_text("İstanbul ıstanbul", false),
            "istanbul istanbul"
        );
        assert_eq!(
            normalize_english_text("\u{0301}Cafe\u{0301}", false),
            "cafe"
        );
    }
}
