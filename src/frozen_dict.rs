use std::collections::HashMap;

pub const CJK_START: u32 = 0x4E00;
pub const CJK_END: u32 = 0x9FFF;
pub const CJK_LEN: usize = (CJK_END - CJK_START + 1) as usize;
pub const MAGIC_BUNDLE: &[u8; 8] = b"PGPYFRZ1";
pub const MAGIC_WORD_HASH: &[u8; 8] = b"PGPYWHS1";

const EMPTY_CHAR_ID: u16 = u16::MAX;
const EMPTY_CP: u32 = u32::MAX;
const EMPTY_NODE: u32 = u32::MAX;
const EMPTY_VAL_LEN: u16 = u16::MAX;
const HASH_EMPTY_KEY_LEN: u8 = 0;

#[inline]
fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

#[inline(always)]
fn decode_u16_le(bytes: [u8; 2]) -> u16 {
    u16::from_le_bytes(bytes)
}

#[inline(always)]
fn decode_u32_le(bytes: [u8; 4]) -> u32 {
    u32::from_le_bytes(bytes)
}

#[inline]
fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

#[inline]
fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

#[inline]
fn hash_u32(value: u32) -> u32 {
    let mut x = value.wrapping_mul(0x9E37_79B9);
    x ^= x >> 16;
    x = x.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 13;
    x
}

#[inline]
fn hash_bytes_64(bytes: &[u8]) -> u64 {
    // Fast deterministic FNV-1a + avalanche finalizer for static frozen hash tables.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    hash ^= hash >> 33;
    hash
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest (zero external dependencies).
pub fn sha256_hex(parts: &[&[u8]]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut block = [0u8; 64];
    let mut block_len = 0usize;
    let mut total_bits: u64 = 0;

    let compress = |state: &mut [u32; 8], chunk: &[u8; 64]| {
        let mut w = [0u32; 64];
        for (i, slot) in w[..16].iter_mut().enumerate() {
            let off = i * 4;
            *slot =
                u32::from_be_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    };

    for part in parts {
        total_bits = total_bits.wrapping_add((part.len() as u64) * 8);
        let mut offset = 0usize;
        while offset < part.len() {
            let take = (64 - block_len).min(part.len() - offset);
            block[block_len..block_len + take].copy_from_slice(&part[offset..offset + take]);
            block_len += take;
            offset += take;
            if block_len == 64 {
                compress(&mut state, &block);
                block_len = 0;
            }
        }
    }

    block[block_len] = 0x80;
    block_len += 1;
    if block_len > 56 {
        block[block_len..64].fill(0);
        compress(&mut state, &block);
        block_len = 0;
    }
    block[block_len..56].fill(0);
    block[56..64].copy_from_slice(&total_bits.to_be_bytes());
    compress(&mut state, &block);

    let mut hex = String::with_capacity(64);
    for word in state {
        for shift in (0..8).rev() {
            let nibble = ((word >> (shift * 4)) & 0xF) as u8;
            hex.push(match nibble {
                0..=9 => (b'0' + nibble) as char,
                _ => (b'a' + (nibble - 10)) as char,
            });
        }
    }
    hex
}

pub fn normalize_first_reading(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut first = true;
    for part in raw.split_whitespace() {
        if let Some(reading) = part.split('|').find(|piece| !piece.is_empty()) {
            if !first {
                out.push(' ');
            }
            first = false;
            if reading.bytes().all(|byte| !byte.is_ascii_uppercase()) {
                out.push_str(reading);
            } else {
                for ch in reading.chars() {
                    out.push(ch.to_ascii_lowercase());
                }
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
pub struct FrozenCharDict<'a> {
    cjk: &'a [[u8; 2]],
    extra: &'a [[u8; 8]],
    extra_mask: usize,
    readings_idx: &'a [[u8; 8]],
    arena: &'a str,
}

impl<'a> FrozenCharDict<'a> {
    #[inline]
    fn reading_by_id(&self, id: u16) -> Option<&'a str> {
        if id == EMPTY_CHAR_ID {
            return None;
        }
        let entry = self.readings_idx[id as usize];
        let off = decode_u32_le([entry[0], entry[1], entry[2], entry[3]]) as usize;
        let len = decode_u16_le([entry[4], entry[5]]) as usize;
        Some(&self.arena[off..off + len])
    }

    #[inline]
    pub fn get(&self, ch: char) -> Option<&'a str> {
        let code = ch as u32;
        if (CJK_START..=CJK_END).contains(&code) {
            let slot = (code - CJK_START) as usize;
            return self.reading_by_id(decode_u16_le(self.cjk[slot]));
        }
        if self.extra.is_empty() {
            return None;
        }
        let mut slot = (hash_u32(code) as usize) & self.extra_mask;
        loop {
            let entry = self.extra[slot];
            let key = decode_u32_le([entry[0], entry[1], entry[2], entry[3]]);
            if key == code {
                return self.reading_by_id(decode_u16_le([entry[4], entry[5]]));
            }
            if key == EMPTY_CP {
                return None;
            }
            slot = (slot + 1) & self.extra_mask;
        }
    }

    #[inline]
    pub fn contains_char(&self, ch: char) -> bool {
        let code = ch as u32;
        if (CJK_START..=CJK_END).contains(&code) {
            let slot = (code - CJK_START) as usize;
            return decode_u16_le(self.cjk[slot]) != EMPTY_CHAR_ID;
        }
        if self.extra.is_empty() {
            return false;
        }
        let mut slot = (hash_u32(code) as usize) & self.extra_mask;
        loop {
            let entry = self.extra[slot];
            let key = decode_u32_le([entry[0], entry[1], entry[2], entry[3]]);
            if key == code {
                return decode_u16_le([entry[4], entry[5]]) != EMPTY_CHAR_ID;
            }
            if key == EMPTY_CP {
                return false;
            }
            slot = (slot + 1) & self.extra_mask;
        }
    }

    pub fn byte_size(&self) -> usize {
        self.cjk.len() * 2 + self.extra.len() * 8 + self.readings_idx.len() * 8 + self.arena.len()
    }
}

#[derive(Clone, Copy)]
pub struct FrozenWordTrie<'a> {
    cjk_roots: &'a [[u8; 4]],
    nodes: &'a [[u8; 12]],
    edges: &'a [[u8; 8]],
    arena: &'a str,
}

impl<'a> FrozenWordTrie<'a> {
    #[inline(always)]
    fn find_root_child(&self, ch: char) -> Option<u32> {
        let code = ch as u32;
        if (CJK_START..=CJK_END).contains(&code) {
            let child = decode_u32_le(self.cjk_roots[(code - CJK_START) as usize]);
            return (child != EMPTY_NODE).then_some(child);
        }
        let root = self.nodes[0];
        let child_start = decode_u32_le([root[4], root[5], root[6], root[7]]) as usize;
        let child_len = decode_u16_le([root[10], root[11]]) as usize;
        self.search_edges(child_start, child_len, code)
    }

    #[inline(always)]
    fn search_edges(&self, child_start: usize, child_len: usize, code: u32) -> Option<u32> {
        if child_len == 0 {
            return None;
        }
        let slice = &self.edges[child_start..child_start + child_len];
        if slice.len() <= 8 {
            for edge in slice {
                let edge_ch = decode_u32_le([edge[0], edge[1], edge[2], edge[3]]);
                if edge_ch >= code {
                    return (edge_ch == code)
                        .then(|| decode_u32_le([edge[4], edge[5], edge[6], edge[7]]));
                }
            }
            return None;
        }
        slice
            .binary_search_by_key(&code, |edge| {
                decode_u32_le([edge[0], edge[1], edge[2], edge[3]])
            })
            .ok()
            .map(|idx| {
                let edge = slice[idx];
                decode_u32_le([edge[4], edge[5], edge[6], edge[7]])
            })
    }

    #[inline]
    pub fn longest_match_slice<T, F>(&self, items: &[T], mut extract: F) -> Option<(usize, &'a str)>
    where
        F: FnMut(&T) -> Option<char>,
    {
        let first_item = items.first()?;
        if self.nodes.is_empty() {
            return None;
        }
        let first_ch = extract(first_item)?;
        let mut node_idx = self.find_root_child(first_ch)?;
        let mut node = self.nodes[node_idx as usize];
        let mut best: Option<(usize, &'a str)> = None;

        let val_len = decode_u16_le([node[8], node[9]]);
        if val_len != EMPTY_VAL_LEN {
            let val_off = decode_u32_le([node[0], node[1], node[2], node[3]]) as usize;
            best = Some((1, &self.arena[val_off..val_off + val_len as usize]));
        }
        let mut child_len = decode_u16_le([node[10], node[11]]) as usize;
        if child_len == 0 {
            return best;
        }

        for (idx, item) in items.iter().enumerate().skip(1) {
            let Some(ch) = extract(item) else {
                break;
            };
            let child_start = decode_u32_le([node[4], node[5], node[6], node[7]]) as usize;
            let Some(next_idx) = self.search_edges(child_start, child_len, ch as u32) else {
                break;
            };
            node_idx = next_idx;
            node = self.nodes[node_idx as usize];
            let val_len = decode_u16_le([node[8], node[9]]);
            if val_len != EMPTY_VAL_LEN {
                let val_off = decode_u32_le([node[0], node[1], node[2], node[3]]) as usize;
                best = Some((idx + 1, &self.arena[val_off..val_off + val_len as usize]));
            }
            child_len = decode_u16_le([node[10], node[11]]) as usize;
            if child_len == 0 {
                break;
            }
        }
        best
    }

    #[inline]
    pub fn longest_match_chars<F>(&self, max_len: usize, mut char_at: F) -> Option<(usize, &'a str)>
    where
        F: FnMut(usize) -> Option<char>,
    {
        if max_len == 0 || self.nodes.is_empty() {
            return None;
        }
        let first_ch = char_at(0)?;
        let mut node_idx = self.find_root_child(first_ch)?;
        let mut node = self.nodes[node_idx as usize];
        let mut best: Option<(usize, &'a str)> = None;

        let val_len = decode_u16_le([node[8], node[9]]);
        if val_len != EMPTY_VAL_LEN {
            let val_off = decode_u32_le([node[0], node[1], node[2], node[3]]) as usize;
            best = Some((1, &self.arena[val_off..val_off + val_len as usize]));
        }
        let mut child_len = decode_u16_le([node[10], node[11]]) as usize;
        if child_len == 0 {
            return best;
        }

        for offset in 1..max_len {
            let Some(ch) = char_at(offset) else {
                break;
            };
            let child_start = decode_u32_le([node[4], node[5], node[6], node[7]]) as usize;
            let Some(next_idx) = self.search_edges(child_start, child_len, ch as u32) else {
                break;
            };
            node_idx = next_idx;
            node = self.nodes[node_idx as usize];
            let val_len = decode_u16_le([node[8], node[9]]);
            if val_len != EMPTY_VAL_LEN {
                let val_off = decode_u32_le([node[0], node[1], node[2], node[3]]) as usize;
                best = Some((offset + 1, &self.arena[val_off..val_off + val_len as usize]));
            }
            child_len = decode_u16_le([node[10], node[11]]) as usize;
            if child_len == 0 {
                break;
            }
        }
        best
    }

    pub fn byte_size(&self) -> usize {
        self.cjk_roots.len() * 4 + self.nodes.len() * 12 + self.edges.len() * 8 + self.arena.len()
    }
}

#[derive(Clone, Copy)]
pub struct FrozenBundle<'a> {
    pub chars: FrozenCharDict<'a>,
    pub words: FrozenWordTrie<'a>,
}

impl<'a> FrozenBundle<'a> {
    pub fn from_bytes(bytes: &'a [u8]) -> Self {
        assert!(bytes.len() >= 68, "frozen bundle too small");
        assert_eq!(&bytes[0..8], MAGIC_BUNDLE, "invalid frozen bundle magic");

        let char_cjk_off = read_u32(bytes, 8) as usize;
        let char_extra_off = read_u32(bytes, 12) as usize;
        let char_extra_slots = read_u32(bytes, 16) as usize;
        let char_idx_off = read_u32(bytes, 20) as usize;
        let char_idx_count = read_u32(bytes, 24) as usize;
        let char_arena_off = read_u32(bytes, 28) as usize;
        let char_arena_len = read_u32(bytes, 32) as usize;

        let word_roots_off = read_u32(bytes, 36) as usize;
        let word_nodes_off = read_u32(bytes, 40) as usize;
        let word_nodes_count = read_u32(bytes, 44) as usize;
        let word_edges_off = read_u32(bytes, 48) as usize;
        let word_edges_count = read_u32(bytes, 52) as usize;
        let word_arena_off = read_u32(bytes, 56) as usize;
        let word_arena_len = read_u32(bytes, 60) as usize;

        let char_arena =
            std::str::from_utf8(&bytes[char_arena_off..char_arena_off + char_arena_len])
                .expect("frozen char arena UTF-8");
        let word_arena =
            std::str::from_utf8(&bytes[word_arena_off..word_arena_off + word_arena_len])
                .expect("frozen word arena UTF-8");

        let (char_cjk, rem) = bytes[char_cjk_off..char_cjk_off + CJK_LEN * 2].as_chunks::<2>();
        debug_assert!(rem.is_empty());
        let (char_extra, rem) =
            bytes[char_extra_off..char_extra_off + char_extra_slots * 8].as_chunks::<8>();
        debug_assert!(rem.is_empty());
        let (char_idx, rem) =
            bytes[char_idx_off..char_idx_off + char_idx_count * 8].as_chunks::<8>();
        debug_assert!(rem.is_empty());

        let (word_roots, rem) =
            bytes[word_roots_off..word_roots_off + CJK_LEN * 4].as_chunks::<4>();
        debug_assert!(rem.is_empty());
        let (word_nodes, rem) =
            bytes[word_nodes_off..word_nodes_off + word_nodes_count * 12].as_chunks::<12>();
        debug_assert!(rem.is_empty());
        let (word_edges, rem) =
            bytes[word_edges_off..word_edges_off + word_edges_count * 8].as_chunks::<8>();
        debug_assert!(rem.is_empty());

        let chars = FrozenCharDict {
            cjk: char_cjk,
            extra: char_extra,
            extra_mask: char_extra_slots.saturating_sub(1),
            readings_idx: char_idx,
            arena: char_arena,
        };
        let words = FrozenWordTrie {
            cjk_roots: word_roots,
            nodes: word_nodes,
            edges: word_edges,
            arena: word_arena,
        };
        Self { chars, words }
    }

    pub fn byte_size(&self) -> usize {
        self.chars.byte_size() + self.words.byte_size()
    }
}

/// Zero-copy open-addressed frozen hash table with per-first-char length bitmask
/// for evaluating frozen hash structures vs frozen/live trie lookups.
#[derive(Clone, Copy)]
pub struct FrozenWordHash<'a> {
    cjk_masks: &'a [[u8; 4]],
    extra_masks: &'a [[u8; 8]],
    slots: &'a [[u8; 12]],
    slot_mask: usize,
    key_arena: &'a [u8],
    val_arena: &'a str,
}

impl<'a> FrozenWordHash<'a> {
    pub fn from_bytes(bytes: &'a [u8]) -> Self {
        assert!(bytes.len() >= 48, "frozen word hash too small");
        assert_eq!(
            &bytes[0..8],
            MAGIC_WORD_HASH,
            "invalid frozen word hash magic"
        );

        let cjk_masks_off = read_u32(bytes, 8) as usize;
        let extra_masks_off = read_u32(bytes, 12) as usize;
        let extra_masks_count = read_u32(bytes, 16) as usize;
        let slots_off = read_u32(bytes, 20) as usize;
        let slots_count = read_u32(bytes, 24) as usize;
        let key_arena_off = read_u32(bytes, 28) as usize;
        let key_arena_len = read_u32(bytes, 32) as usize;
        let val_arena_off = read_u32(bytes, 36) as usize;
        let val_arena_len = read_u32(bytes, 40) as usize;

        let val_arena = std::str::from_utf8(&bytes[val_arena_off..val_arena_off + val_arena_len])
            .expect("frozen word hash value arena UTF-8");

        let (cjk_masks, rem) = bytes[cjk_masks_off..cjk_masks_off + CJK_LEN * 4].as_chunks::<4>();
        debug_assert!(rem.is_empty());
        let (extra_masks, rem) =
            bytes[extra_masks_off..extra_masks_off + extra_masks_count * 8].as_chunks::<8>();
        debug_assert!(rem.is_empty());
        let (slots, rem) = bytes[slots_off..slots_off + slots_count * 12].as_chunks::<12>();
        debug_assert!(rem.is_empty());

        Self {
            cjk_masks,
            extra_masks,
            slots,
            slot_mask: slots_count.saturating_sub(1),
            key_arena: &bytes[key_arena_off..key_arena_off + key_arena_len],
            val_arena,
        }
    }

    #[inline]
    fn first_char_len_mask(&self, ch: char) -> u32 {
        let code = ch as u32;
        if (CJK_START..=CJK_END).contains(&code) {
            return decode_u32_le(self.cjk_masks[(code - CJK_START) as usize]);
        }
        self.extra_masks
            .binary_search_by_key(&code, |entry| {
                decode_u32_le([entry[0], entry[1], entry[2], entry[3]])
            })
            .map_or(0, |idx| {
                let entry = self.extra_masks[idx];
                decode_u32_le([entry[4], entry[5], entry[6], entry[7]])
            })
    }

    #[inline]
    pub fn get(&self, key: &[u8]) -> Option<&'a str> {
        if key.is_empty() || key.len() > u8::MAX as usize || self.slots.is_empty() {
            return None;
        }
        let hash = hash_bytes_64(key);
        let tag = (hash >> 48) as u16;
        let mut slot = (hash as usize) & self.slot_mask;
        loop {
            let entry = self.slots[slot];
            let key_len = entry[8];
            if key_len == HASH_EMPTY_KEY_LEN {
                return None;
            }
            if key_len as usize == key.len() && decode_u16_le([entry[10], entry[11]]) == tag {
                let key_off = decode_u32_le([entry[0], entry[1], entry[2], entry[3]]) as usize;
                if &self.key_arena[key_off..key_off + key.len()] == key {
                    let val_off = decode_u32_le([entry[4], entry[5], entry[6], entry[7]]) as usize;
                    let val_len = entry[9] as usize;
                    return Some(&self.val_arena[val_off..val_off + val_len]);
                }
            }
            slot = (slot + 1) & self.slot_mask;
        }
    }

    /// Longest prefix match probing only char lengths marked in `first_char_len_mask`,
    /// from longest available length down to shortest.
    #[inline]
    pub fn longest_match_slice<T, F>(&self, items: &[T], mut extract: F) -> Option<(usize, &'a str)>
    where
        F: FnMut(&T) -> Option<char>,
    {
        let first_item = items.first()?;
        let first = extract(first_item)?;
        let mask = self.first_char_len_mask(first);
        if mask == 0 {
            return None;
        }

        let max_candidate_len = (32 - mask.leading_zeros()) as usize;
        let limit = items.len().min(max_candidate_len);
        let mut utf8_buf = [0u8; 128];
        let mut char_ends = [0usize; 32];
        let first_len = first.len_utf8();
        first.encode_utf8(&mut utf8_buf);
        char_ends[0] = first_len;
        let mut byte_len = first_len;
        let mut avail = 1usize;

        for item in items[1..limit].iter() {
            let Some(ch) = extract(item) else {
                break;
            };
            let encoded_len = ch.len_utf8();
            if byte_len + encoded_len > utf8_buf.len() || avail >= char_ends.len() {
                break;
            }
            ch.encode_utf8(&mut utf8_buf[byte_len..]);
            byte_len += encoded_len;
            char_ends[avail] = byte_len;
            avail += 1;
        }

        let mut active_mask = if avail >= 32 {
            mask
        } else {
            mask & ((1u32 << avail) - 1)
        };
        while active_mask != 0 {
            let len = (32 - active_mask.leading_zeros()) as usize;
            active_mask &= !(1u32 << (len - 1));
            let slice = &utf8_buf[..char_ends[len - 1]];
            if let Some(reading) = self.get(slice) {
                return Some((len, reading));
            }
        }
        None
    }

    #[inline]
    pub fn longest_match_chars<F>(&self, max_len: usize, mut char_at: F) -> Option<(usize, &'a str)>
    where
        F: FnMut(usize) -> Option<char>,
    {
        if max_len == 0 {
            return None;
        }
        let first = char_at(0)?;
        let mask = self.first_char_len_mask(first);
        if mask == 0 {
            return None;
        }

        let max_candidate_len = (32 - mask.leading_zeros()) as usize;
        let limit = max_len.min(max_candidate_len);
        let mut utf8_buf = [0u8; 128];
        let mut char_ends = [0usize; 32];
        let mut byte_len = 0usize;
        let mut avail = 0usize;

        for idx in 0..limit {
            let Some(ch) = (if idx == 0 { Some(first) } else { char_at(idx) }) else {
                break;
            };
            let encoded_len = ch.len_utf8();
            if byte_len + encoded_len > utf8_buf.len() || avail >= char_ends.len() {
                break;
            }
            ch.encode_utf8(&mut utf8_buf[byte_len..]);
            byte_len += encoded_len;
            char_ends[avail] = byte_len;
            avail += 1;
        }

        let mut active_mask = if avail >= 32 {
            mask
        } else {
            mask & ((1u32 << avail) - 1)
        };
        while active_mask != 0 {
            let len = (32 - active_mask.leading_zeros()) as usize;
            active_mask &= !(1u32 << (len - 1));
            let slice = &utf8_buf[..char_ends[len - 1]];
            if let Some(reading) = self.get(slice) {
                return Some((len, reading));
            }
        }
        None
    }

    pub fn byte_size(&self) -> usize {
        self.cjk_masks.len() * 4
            + self.extra_masks.len() * 8
            + self.slots.len() * 12
            + self.key_arena.len()
            + self.val_arena.len()
    }
}

fn parse_csv_pairs(csv_text: &str) -> Vec<(&str, &str)> {
    let mut rows = Vec::new();
    for line in csv_text.lines() {
        let row = line.trim_end_matches('\r');
        if row.is_empty() {
            continue;
        }
        if let Some((first, second)) = row.split_once(',') {
            rows.push((first, second));
        }
    }
    rows
}

fn pad4(buf: &mut Vec<u8>) {
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}

pub fn build_frozen_bundle_bytes(mapping_csv: &str, words_csv: &str) -> Vec<u8> {
    let mut mapping_rows = parse_csv_pairs(mapping_csv);
    // Match seed_embedded_dictionary_data() which guarantees (' ', ' ') exists.
    if !mapping_rows.iter().any(|(k, _)| *k == " ") {
        mapping_rows.push((" ", " "));
    }
    let word_rows = parse_csv_pairs(words_csv);

    // 1. Build interned char readings + CJK table + non-CJK frozen hash.
    let mut char_reading_intern: HashMap<String, u16> = HashMap::new();
    let mut char_readings_idx: Vec<(u32, u16)> = Vec::new();
    let mut char_arena = String::new();

    let mut intern_char_reading = |reading: String| -> u16 {
        if let Some(&id) = char_reading_intern.get(&reading) {
            return id;
        }
        let off = u32::try_from(char_arena.len()).expect("char arena overflow");
        let len = u16::try_from(reading.len()).expect("char reading overflow");
        char_arena.push_str(&reading);
        let id = u16::try_from(char_readings_idx.len()).expect("char unique readings exceeded u16");
        assert!(id != EMPTY_CHAR_ID);
        char_readings_idx.push((off, len));
        char_reading_intern.insert(reading, id);
        id
    };

    let mut cjk_chars = vec![EMPTY_CHAR_ID; CJK_LEN];
    let mut extra_chars: Vec<(u32, u16)> = Vec::new();
    let mut seen_extra: HashMap<u32, usize> = HashMap::new();

    for (key, raw_pinyin) in mapping_rows {
        let mut chars = key.chars();
        let Some(ch) = chars.next() else {
            continue;
        };
        if chars.next().is_some() {
            continue;
        }
        let reading_id = intern_char_reading(normalize_first_reading(raw_pinyin));
        let code = ch as u32;
        if (CJK_START..=CJK_END).contains(&code) {
            cjk_chars[(code - CJK_START) as usize] = reading_id;
        } else if let Some(&idx) = seen_extra.get(&code) {
            extra_chars[idx].1 = reading_id;
        } else {
            seen_extra.insert(code, extra_chars.len());
            extra_chars.push((code, reading_id));
        }
    }

    let extra_slots = if extra_chars.is_empty() {
        0usize
    } else {
        ((extra_chars.len() * 10) / 7 + 1).next_power_of_two()
    };
    let mut extra_table = vec![(EMPTY_CP, EMPTY_CHAR_ID); extra_slots];
    let extra_mask = extra_slots.saturating_sub(1);
    for (code, reading_id) in extra_chars {
        let mut slot = (hash_u32(code) as usize) & extra_mask;
        while extra_table[slot].0 != EMPTY_CP {
            slot = (slot + 1) & extra_mask;
        }
        extra_table[slot] = (code, reading_id);
    }

    // 2. Build interned flat frozen word trie.
    let mut word_val_intern: HashMap<String, (u32, u16)> = HashMap::new();
    let mut word_arena = String::new();
    let mut dedup_words: HashMap<&str, (u32, u16)> = HashMap::with_capacity(word_rows.len());

    for (word, raw_pinyin) in word_rows {
        if word.is_empty() {
            continue;
        }
        let reading = normalize_first_reading(raw_pinyin);
        let span = if let Some(&existing) = word_val_intern.get(&reading) {
            existing
        } else {
            let off = u32::try_from(word_arena.len()).expect("word value arena overflow");
            let len = u16::try_from(reading.len()).expect("word reading len overflow");
            assert!(len != EMPTY_VAL_LEN);
            word_arena.push_str(&reading);
            let span = (off, len);
            word_val_intern.insert(reading, span);
            span
        };
        dedup_words.insert(word, span);
    }

    let mut sorted_words: Vec<(&str, (u32, u16))> = dedup_words.into_iter().collect();
    sorted_words.sort_unstable_by(|a, b| a.0.cmp(b.0));

    let estimated = sorted_words.len().saturating_mul(3) / 2 + 1;
    let mut nodes: Vec<(u32, u32, u16, u16)> = Vec::with_capacity(estimated);
    let mut edges: Vec<(u32, u32)> = Vec::with_capacity(estimated);
    nodes.push((0, 0, EMPTY_VAL_LEN, 0));

    let mut queue: Vec<(u32, usize, usize, usize)> = Vec::with_capacity(estimated);
    if !sorted_words.is_empty() {
        queue.push((0, 0, sorted_words.len(), 0));
    }
    let mut head = 0usize;
    while head < queue.len() {
        let (node_idx, mut lo, hi, byte_offset) = queue[head];
        head += 1;

        if sorted_words[lo].0.len() == byte_offset {
            let (val_off, val_len) = sorted_words[lo].1;
            nodes[node_idx as usize].0 = val_off;
            nodes[node_idx as usize].2 = val_len;
            lo += 1;
        }

        let child_start = u32::try_from(edges.len()).expect("frozen trie edge overflow");
        let mut i = lo;
        while i < hi {
            let key_i = sorted_words[i].0;
            let ch = key_i[byte_offset..]
                .chars()
                .next()
                .expect("trie suffix non-empty");
            let next_offset = byte_offset + ch.len_utf8();
            let ch_bytes = &key_i.as_bytes()[byte_offset..next_offset];

            let mut group_end = i + 1;
            while group_end < hi {
                let key_g = sorted_words[group_end].0;
                if key_g.len() >= next_offset
                    && &key_g.as_bytes()[byte_offset..next_offset] == ch_bytes
                {
                    group_end += 1;
                } else {
                    break;
                }
            }

            let child_idx = u32::try_from(nodes.len()).expect("frozen trie node overflow");
            nodes.push((0, 0, EMPTY_VAL_LEN, 0));
            edges.push((ch as u32, child_idx));
            queue.push((child_idx, i, group_end, next_offset));
            i = group_end;
        }

        let child_len = u16::try_from(edges.len() - child_start as usize)
            .expect("frozen trie node child_len exceeded u16");
        nodes[node_idx as usize].1 = child_start;
        nodes[node_idx as usize].3 = child_len;
    }

    let mut word_cjk_roots = vec![EMPTY_NODE; CJK_LEN];
    let root_start = nodes[0].1 as usize;
    let root_len = nodes[0].3 as usize;
    for &(code, child) in &edges[root_start..root_start + root_len] {
        if (CJK_START..=CJK_END).contains(&code) {
            word_cjk_roots[(code - CJK_START) as usize] = child;
        }
    }

    // 3. Serialize bundle with 4-byte aligned sections.
    let mut out = Vec::with_capacity(
        68 + CJK_LEN * 2
            + extra_slots * 8
            + char_readings_idx.len() * 8
            + char_arena.len()
            + CJK_LEN * 4
            + nodes.len() * 12
            + edges.len() * 8
            + word_arena.len()
            + 64,
    );
    out.extend_from_slice(&[0u8; 68]);

    pad4(&mut out);
    let char_cjk_off = u32::try_from(out.len()).unwrap();
    for id in cjk_chars {
        push_u16(&mut out, id);
    }

    pad4(&mut out);
    let char_extra_off = u32::try_from(out.len()).unwrap();
    for (code, id) in extra_table {
        push_u32(&mut out, code);
        push_u16(&mut out, id);
        push_u16(&mut out, 0);
    }

    pad4(&mut out);
    let char_idx_off = u32::try_from(out.len()).unwrap();
    for (off, len) in &char_readings_idx {
        push_u32(&mut out, *off);
        push_u16(&mut out, *len);
        push_u16(&mut out, 0);
    }

    pad4(&mut out);
    let char_arena_off = u32::try_from(out.len()).unwrap();
    out.extend_from_slice(char_arena.as_bytes());

    pad4(&mut out);
    let word_roots_off = u32::try_from(out.len()).unwrap();
    for root in word_cjk_roots {
        push_u32(&mut out, root);
    }

    pad4(&mut out);
    let word_nodes_off = u32::try_from(out.len()).unwrap();
    for (val_off, child_start, val_len, child_len) in &nodes {
        push_u32(&mut out, *val_off);
        push_u32(&mut out, *child_start);
        push_u16(&mut out, *val_len);
        push_u16(&mut out, *child_len);
    }

    pad4(&mut out);
    let word_edges_off = u32::try_from(out.len()).unwrap();
    for (ch, child) in &edges {
        push_u32(&mut out, *ch);
        push_u32(&mut out, *child);
    }

    pad4(&mut out);
    let word_arena_off = u32::try_from(out.len()).unwrap();
    out.extend_from_slice(word_arena.as_bytes());

    // Write header.
    out[0..8].copy_from_slice(MAGIC_BUNDLE);
    let header_vals: [u32; 15] = [
        char_cjk_off,
        char_extra_off,
        u32::try_from(extra_slots).unwrap(),
        char_idx_off,
        u32::try_from(char_readings_idx.len()).unwrap(),
        char_arena_off,
        u32::try_from(char_arena.len()).unwrap(),
        word_roots_off,
        word_nodes_off,
        u32::try_from(nodes.len()).unwrap(),
        word_edges_off,
        u32::try_from(edges.len()).unwrap(),
        word_arena_off,
        u32::try_from(word_arena.len()).unwrap(),
        0,
    ];
    for (i, val) in header_vals.iter().enumerate() {
        let pos = 8 + i * 4;
        out[pos..pos + 4].copy_from_slice(&val.to_le_bytes());
    }
    out
}

pub fn build_frozen_word_hash_bytes(words_csv: &str) -> Vec<u8> {
    let word_rows = parse_csv_pairs(words_csv);

    let mut val_intern: HashMap<String, (u32, u8)> = HashMap::new();
    let mut val_arena = String::new();
    let mut dedup_words: HashMap<&str, (u32, u8)> = HashMap::with_capacity(word_rows.len());

    for (word, raw_pinyin) in word_rows {
        if word.is_empty() || word.len() > u8::MAX as usize {
            continue;
        }
        let reading = normalize_first_reading(raw_pinyin);
        let val_span = if let Some(&existing) = val_intern.get(&reading) {
            existing
        } else {
            let off = u32::try_from(val_arena.len()).expect("word hash val arena overflow");
            let len = u8::try_from(reading.len()).expect("word hash reading > 255 bytes");
            val_arena.push_str(&reading);
            let span = (off, len);
            val_intern.insert(reading, span);
            span
        };
        dedup_words.insert(word, val_span);
    }

    let mut cjk_masks = vec![0u32; CJK_LEN];
    let mut extra_masks_map: HashMap<u32, u32> = HashMap::new();

    // Target <= 75% load factor with power-of-two capacity.
    let slots_count = ((dedup_words.len() * 4) / 3 + 1).next_power_of_two();
    let slot_mask = slots_count - 1;
    // (key_off, val_off, key_len, val_len, tag)
    let mut slots: Vec<(u32, u32, u8, u8, u16)> =
        vec![(0, 0, HASH_EMPTY_KEY_LEN, 0, 0); slots_count];
    let mut key_arena: Vec<u8> = Vec::with_capacity(dedup_words.len() * 9);

    let mut entries: Vec<(&str, (u32, u8))> = dedup_words.into_iter().collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(b.0));

    for (word, (val_off, val_len)) in entries {
        let first_ch = word.chars().next().unwrap();
        let char_len = word.chars().count();
        assert!(
            (1..=32).contains(&char_len),
            "word char length {char_len} exceeded 32-bit mask"
        );
        let bit = 1u32 << (char_len - 1);
        let code = first_ch as u32;
        if (CJK_START..=CJK_END).contains(&code) {
            cjk_masks[(code - CJK_START) as usize] |= bit;
        } else {
            *extra_masks_map.entry(code).or_insert(0) |= bit;
        }

        let key_off = u32::try_from(key_arena.len()).expect("word hash key arena overflow");
        let key_len = u8::try_from(word.len()).unwrap();
        key_arena.extend_from_slice(word.as_bytes());

        let hash = hash_bytes_64(word.as_bytes());
        let tag = (hash >> 48) as u16;
        let mut pos = (hash as usize) & slot_mask;
        let mut dist = 0usize;
        let mut cur = (key_off, val_off, key_len, val_len, tag);

        // Robin-Hood insertion to minimize worst-case probe length.
        loop {
            if slots[pos].2 == HASH_EMPTY_KEY_LEN {
                slots[pos] = cur;
                break;
            }
            let existing = slots[pos];
            let ex_key = &key_arena[existing.0 as usize..existing.0 as usize + existing.2 as usize];
            let ex_home = (hash_bytes_64(ex_key) as usize) & slot_mask;
            let ex_dist = pos.wrapping_sub(ex_home) & slot_mask;
            if ex_dist < dist {
                slots[pos] = cur;
                cur = existing;
                dist = ex_dist;
            }
            pos = (pos + 1) & slot_mask;
            dist += 1;
        }
    }

    let mut extra_masks: Vec<(u32, u32)> = extra_masks_map.into_iter().collect();
    extra_masks.sort_unstable_by_key(|&(code, _)| code);

    let mut out = Vec::with_capacity(
        48 + CJK_LEN * 4
            + extra_masks.len() * 8
            + slots_count * 12
            + key_arena.len()
            + val_arena.len()
            + 32,
    );
    out.extend_from_slice(&[0u8; 48]);

    pad4(&mut out);
    let cjk_masks_off = u32::try_from(out.len()).unwrap();
    for mask in cjk_masks {
        push_u32(&mut out, mask);
    }

    pad4(&mut out);
    let extra_masks_off = u32::try_from(out.len()).unwrap();
    for (code, mask) in &extra_masks {
        push_u32(&mut out, *code);
        push_u32(&mut out, *mask);
    }

    pad4(&mut out);
    let slots_off = u32::try_from(out.len()).unwrap();
    for (key_off, val_off, key_len, val_len, tag) in slots {
        push_u32(&mut out, key_off);
        push_u32(&mut out, val_off);
        out.push(key_len);
        out.push(val_len);
        push_u16(&mut out, tag);
    }

    pad4(&mut out);
    let key_arena_off = u32::try_from(out.len()).unwrap();
    out.extend_from_slice(&key_arena);

    pad4(&mut out);
    let val_arena_off = u32::try_from(out.len()).unwrap();
    out.extend_from_slice(val_arena.as_bytes());

    out[0..8].copy_from_slice(MAGIC_WORD_HASH);
    let header_vals: [u32; 10] = [
        cjk_masks_off,
        extra_masks_off,
        u32::try_from(extra_masks.len()).unwrap(),
        slots_off,
        u32::try_from(slots_count).unwrap(),
        key_arena_off,
        u32::try_from(key_arena.len()).unwrap(),
        val_arena_off,
        u32::try_from(val_arena.len()).unwrap(),
        0,
    ];
    for (i, val) in header_vals.iter().enumerate() {
        let pos = 8 + i * 4;
        out[pos..pos + 4].copy_from_slice(&val.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_fips_vectors() {
        assert_eq!(
            sha256_hex(&[b""]),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(&[b"abc"]),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(&[b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"]),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(
            sha256_hex(&[b"ab", b"c"]),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn frozen_bundle_and_hash_match_roundtrip() {
        let mapping = "〇,|ling|yuan|\n葛,|ge|\n优,|you|\n𰻞,|bian|\n";
        let words = "葛,singleton\n葛优,ge you\n葛优躺,ge you tang\n𰻞优,bian you\n";

        let bundle_bytes = build_frozen_bundle_bytes(mapping, words);
        let bundle = FrozenBundle::from_bytes(&bundle_bytes);
        assert_eq!(bundle.chars.get('〇'), Some("ling"));
        assert_eq!(bundle.chars.get('葛'), Some("ge"));
        assert_eq!(bundle.chars.get('𰻞'), Some("bian"));
        assert_eq!(bundle.chars.get(' '), Some(""));
        assert_eq!(bundle.chars.get('未'), None);
        assert!(bundle.chars.contains_char('〇'));
        assert!(bundle.chars.contains_char('葛'));
        assert!(!bundle.chars.contains_char('未'));

        let mut unaligned = vec![0u8; 1 + bundle_bytes.len()];
        unaligned[1..].copy_from_slice(&bundle_bytes);
        let unaligned_bundle = FrozenBundle::from_bytes(&unaligned[1..]);
        assert_eq!(unaligned_bundle.chars.get('葛'), Some("ge"));

        let hash_bytes = build_frozen_word_hash_bytes(words);
        let word_hash = FrozenWordHash::from_bytes(&hash_bytes);

        for probe in ["葛优躺着", "葛优啊", "葛啊", "𰻞优", "未知"] {
            let chars: Vec<char> = probe.chars().collect();
            let trie_match = bundle
                .words
                .longest_match_chars(chars.len(), |idx| chars.get(idx).copied());
            let hash_match =
                word_hash.longest_match_chars(chars.len(), |idx| chars.get(idx).copied());
            assert_eq!(trie_match, hash_match, "probe={probe}");
            assert_eq!(
                bundle.words.longest_match_slice(&chars, |&c| Some(c)),
                trie_match
            );
            assert_eq!(
                word_hash.longest_match_slice(&chars, |&c| Some(c)),
                hash_match
            );
        }
        let probe: Vec<char> = "葛优躺着".chars().collect();
        assert_eq!(
            bundle.words.longest_match_slice(&probe, |&c| Some(c)),
            Some((3, "ge you tang"))
        );
    }
}
