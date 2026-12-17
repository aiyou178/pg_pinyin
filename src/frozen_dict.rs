use std::collections::HashMap;
use std::io;

pub const CJK_START: u32 = 0x4E00;
pub const CJK_END: u32 = 0x9FFF;
pub const CJK_LEN: usize = (CJK_END - CJK_START + 1) as usize;
pub const MAGIC_BUNDLE: &[u8; 8] = b"PGPYBD02";
pub const MAGIC_WORD_HASH: &[u8; 8] = b"PGPYWHS1";

const EMPTY_CHAR_ID: u16 = u16::MAX;
const EMPTY_ROOT_NODE: u16 = u16::MAX;
const EMPTY_VAL_LEN: u8 = u8::MAX;
const EMPTY_VAL_PACKED: u32 = (EMPTY_VAL_LEN as u32) << 24;
const NODE_TAIL_FLAG: u32 = 0x8000_0000;
const MAX_VAL_OFF: u32 = 0x00FF_FFFF;
const MAX_CHILD_START: u32 = 0x000F_FFFF;
const MAX_CHILD_LEN: usize = 0x07FF;
const MAX_TAIL_OFF: u32 = 0x007F_FFFF;
const MAX_TAIL_LEN: usize = u8::MAX as usize;
const BUNDLE_HEADER_LEN: usize = 84;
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

#[inline(always)]
fn pack_node_val(val_off: u32, val_len: u8) -> u32 {
    (u32::from(val_len) << 24) | val_off
}

fn write_csv_field<W: io::Write>(writer: &mut W, field: &str) -> io::Result<()> {
    if !field.is_empty()
        && !field.starts_with(' ')
        && !field.ends_with(' ')
        && !field
            .bytes()
            .any(|b| matches!(b, b',' | b'"' | b'\n' | b'\r'))
    {
        return writer.write_all(field.as_bytes());
    }
    writer.write_all(b"\"")?;
    let mut first = true;
    for part in field.split('"') {
        if !first {
            writer.write_all(b"\"\"")?;
        }
        first = false;
        writer.write_all(part.as_bytes())?;
    }
    writer.write_all(b"\"")
}

fn write_csv_pair<W: io::Write>(writer: &mut W, key: &str, val: &str) -> io::Result<()> {
    write_csv_field(writer, key)?;
    writer.write_all(b",")?;
    write_csv_field(writer, val)?;
    writer.write_all(b"\n")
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
    extra: &'a [[u8; 6]],
    readings_idx: &'a [[u8; 8]],
    arena: &'a str,
    ascii_mask: u128,
    bmp_page_mask: u64,
}

impl<'a> FrozenCharDict<'a> {
    #[inline(always)]
    fn first_reading_by_id(&self, id: u16) -> Option<&'a str> {
        if id == EMPTY_CHAR_ID {
            return None;
        }
        let entry = self.readings_idx[id as usize];
        let raw_off = decode_u32_le([entry[0], entry[1], entry[2], entry[3]]) as usize;
        let first_delta = entry[5] as usize;
        let first_len = entry[6] as usize;
        let start = raw_off + first_delta;
        Some(&self.arena[start..start + first_len])
    }

    #[inline(always)]
    fn raw_reading_by_id(&self, id: u16) -> &'a str {
        let entry = self.readings_idx[id as usize];
        let raw_off = decode_u32_le([entry[0], entry[1], entry[2], entry[3]]) as usize;
        let raw_len = entry[4] as usize;
        &self.arena[raw_off..raw_off + raw_len]
    }

    #[inline]
    pub fn get(&self, ch: char) -> Option<&'a str> {
        let code = ch as u32;
        if (CJK_START..=CJK_END).contains(&code) {
            let slot = (code - CJK_START) as usize;
            return self.first_reading_by_id(decode_u16_le(self.cjk[slot]));
        }
        if code < 128 && (self.ascii_mask & (1u128 << code)) == 0 {
            return None;
        }
        if code < 0x1_0000 && (self.bmp_page_mask & (1u64 << (code >> 10))) == 0 {
            return None;
        }
        self.extra
            .binary_search_by_key(&code, |entry| {
                decode_u32_le([entry[0], entry[1], entry[2], entry[3]])
            })
            .ok()
            .and_then(|idx| {
                let entry = self.extra[idx];
                self.first_reading_by_id(decode_u16_le([entry[4], entry[5]]))
            })
    }

    #[inline]
    pub fn contains_char(&self, ch: char) -> bool {
        let code = ch as u32;
        if (CJK_START..=CJK_END).contains(&code) {
            let slot = (code - CJK_START) as usize;
            return decode_u16_le(self.cjk[slot]) != EMPTY_CHAR_ID;
        }
        if code < 128 {
            return (self.ascii_mask & (1u128 << code)) != 0;
        }
        if code < 0x1_0000 && (self.bmp_page_mask & (1u64 << (code >> 10))) == 0 {
            return false;
        }
        self.extra
            .binary_search_by_key(&code, |entry| {
                decode_u32_le([entry[0], entry[1], entry[2], entry[3]])
            })
            .is_ok()
    }

    pub fn for_each_raw_entry<F>(&self, mut f: F)
    where
        F: FnMut(char, &'a str),
    {
        for (idx, &slot) in self.cjk.iter().enumerate() {
            let id = decode_u16_le(slot);
            if id != EMPTY_CHAR_ID {
                let ch = char::from_u32(CJK_START + idx as u32).expect("CJK scalar");
                f(ch, self.raw_reading_by_id(id));
            }
        }
        for entry in self.extra {
            let code = decode_u32_le([entry[0], entry[1], entry[2], entry[3]]);
            let id = decode_u16_le([entry[4], entry[5]]);
            if id != EMPTY_CHAR_ID {
                let ch = char::from_u32(code).expect("frozen extra char scalar");
                f(ch, self.raw_reading_by_id(id));
            }
        }
    }

    pub fn write_mapping_csv<W: io::Write>(&self, writer: &mut W) -> io::Result<()> {
        let mut err: Option<io::Error> = None;
        let mut ch_buf = [0u8; 4];
        self.for_each_raw_entry(|ch, raw| {
            if err.is_some() {
                return;
            }
            let key = ch.encode_utf8(&mut ch_buf);
            if let Err(write_err) = write_csv_pair(writer, key, raw) {
                err = Some(write_err);
            }
        });
        match err {
            Some(write_err) => Err(write_err),
            None => Ok(()),
        }
    }

    pub fn byte_size(&self) -> usize {
        self.cjk.len() * 2 + self.extra.len() * 6 + self.readings_idx.len() * 8 + self.arena.len()
    }
}

#[derive(Clone, Copy)]
pub struct FrozenWordTrie<'a> {
    cjk_roots: &'a [[u8; 2]],
    root_edge_len: usize,
    nodes: &'a [[u8; 8]],
    edges: &'a [[u8; 4]],
    tail_arena: &'a str,
    arena: &'a str,
}

impl<'a> FrozenWordTrie<'a> {
    #[inline(always)]
    fn node_val(&self, val_packed: u32) -> Option<&'a str> {
        let val_len = (val_packed >> 24) as u8;
        if val_len == EMPTY_VAL_LEN {
            return None;
        }
        let val_off = (val_packed & MAX_VAL_OFF) as usize;
        Some(&self.arena[val_off..val_off + val_len as usize])
    }

    #[inline(always)]
    fn node_tail(&self, meta: u32) -> &'a str {
        let tail_off = (meta & MAX_TAIL_OFF) as usize;
        let tail_len = ((meta >> 23) & 0xFF) as usize;
        &self.tail_arena[tail_off..tail_off + tail_len]
    }

    #[inline(always)]
    fn find_root_child(&self, ch: char) -> Option<u32> {
        let code = ch as u32;
        if (CJK_START..=CJK_END).contains(&code) {
            let child = decode_u16_le(self.cjk_roots[(code - CJK_START) as usize]);
            return (child != EMPTY_ROOT_NODE).then_some(u32::from(child));
        }
        self.search_edges(0, self.root_edge_len, code)
    }

    #[inline(always)]
    fn search_edges(&self, child_start: usize, child_len: usize, code: u32) -> Option<u32> {
        if child_len == 0 {
            return None;
        }
        let slice = &self.edges[child_start..child_start + child_len];
        if slice.len() <= 8 {
            for (idx, edge) in slice.iter().enumerate() {
                let edge_ch = decode_u32_le(*edge);
                if edge_ch >= code {
                    return (edge_ch == code).then_some((child_start + idx + 1) as u32);
                }
            }
            return None;
        }
        slice
            .binary_search_by_key(&code, |edge| decode_u32_le(*edge))
            .ok()
            .map(|idx| (child_start + idx + 1) as u32)
    }

    #[inline(always)]
    fn match_tail_slice<T, F>(&self, tail: &str, rest: &[T], extract: &mut F) -> Option<usize>
    where
        F: FnMut(&T) -> Option<char>,
    {
        let mut iter = rest.iter();
        let mut count = 0usize;
        for expected in tail.chars() {
            let item = iter.next()?;
            if extract(item)? != expected {
                return None;
            }
            count += 1;
        }
        Some(count)
    }

    #[inline(always)]
    fn match_tail_chars<F>(
        &self,
        tail: &str,
        start_offset: usize,
        max_len: usize,
        char_at: &mut F,
    ) -> Option<usize>
    where
        F: FnMut(usize) -> Option<char>,
    {
        let mut offset = start_offset;
        for expected in tail.chars() {
            if offset >= max_len {
                return None;
            }
            if char_at(offset)? != expected {
                return None;
            }
            offset += 1;
        }
        Some(offset - start_offset)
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
        let root_child = self.find_root_child(first_ch)?;
        let mut node = self.nodes[root_child as usize];
        let mut val_packed = decode_u32_le([node[0], node[1], node[2], node[3]]);
        let mut meta = decode_u32_le([node[4], node[5], node[6], node[7]]);

        if (meta & NODE_TAIL_FLAG) != 0 {
            let tail = self.node_tail(meta);
            if let Some(tail_chars) = self.match_tail_slice(tail, &items[1..], &mut extract)
                && let Some(val) = self.node_val(val_packed)
            {
                return Some((1 + tail_chars, val));
            }
            return None;
        }

        let mut best: Option<(usize, &'a str)> = self.node_val(val_packed).map(|val| (1, val));
        let mut child_len = ((meta >> 20) & MAX_CHILD_LEN as u32) as usize;
        if child_len == 0 {
            return best;
        }

        for (idx, item) in items.iter().enumerate().skip(1) {
            let Some(ch) = extract(item) else {
                break;
            };
            let child_start = (meta & MAX_CHILD_START) as usize;
            let Some(next_idx) = self.search_edges(child_start, child_len, ch as u32) else {
                break;
            };
            node = self.nodes[next_idx as usize];
            val_packed = decode_u32_le([node[0], node[1], node[2], node[3]]);
            meta = decode_u32_le([node[4], node[5], node[6], node[7]]);

            if (meta & NODE_TAIL_FLAG) != 0 {
                let tail = self.node_tail(meta);
                if let Some(tail_chars) =
                    self.match_tail_slice(tail, &items[idx + 1..], &mut extract)
                    && let Some(val) = self.node_val(val_packed)
                {
                    return Some((idx + 1 + tail_chars, val));
                }
                break;
            }

            if let Some(val) = self.node_val(val_packed) {
                best = Some((idx + 1, val));
            }
            child_len = ((meta >> 20) & MAX_CHILD_LEN as u32) as usize;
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
        let root_child = self.find_root_child(first_ch)?;
        let mut node = self.nodes[root_child as usize];
        let mut val_packed = decode_u32_le([node[0], node[1], node[2], node[3]]);
        let mut meta = decode_u32_le([node[4], node[5], node[6], node[7]]);

        if (meta & NODE_TAIL_FLAG) != 0 {
            let tail = self.node_tail(meta);
            if let Some(tail_chars) = self.match_tail_chars(tail, 1, max_len, &mut char_at)
                && let Some(val) = self.node_val(val_packed)
            {
                return Some((1 + tail_chars, val));
            }
            return None;
        }

        let mut best: Option<(usize, &'a str)> = self.node_val(val_packed).map(|val| (1, val));
        let mut child_len = ((meta >> 20) & MAX_CHILD_LEN as u32) as usize;
        if child_len == 0 {
            return best;
        }

        for offset in 1..max_len {
            let Some(ch) = char_at(offset) else {
                break;
            };
            let child_start = (meta & MAX_CHILD_START) as usize;
            let Some(next_idx) = self.search_edges(child_start, child_len, ch as u32) else {
                break;
            };
            node = self.nodes[next_idx as usize];
            val_packed = decode_u32_le([node[0], node[1], node[2], node[3]]);
            meta = decode_u32_le([node[4], node[5], node[6], node[7]]);

            if (meta & NODE_TAIL_FLAG) != 0 {
                let tail = self.node_tail(meta);
                if let Some(tail_chars) =
                    self.match_tail_chars(tail, offset + 1, max_len, &mut char_at)
                    && let Some(val) = self.node_val(val_packed)
                {
                    return Some((offset + 1 + tail_chars, val));
                }
                break;
            }

            if let Some(val) = self.node_val(val_packed) {
                best = Some((offset + 1, val));
            }
            child_len = ((meta >> 20) & MAX_CHILD_LEN as u32) as usize;
            if child_len == 0 {
                break;
            }
        }
        best
    }

    pub fn for_each_entry<F>(&self, mut f: F)
    where
        F: FnMut(&str, &'a str),
    {
        if self.nodes.is_empty() || self.root_edge_len == 0 {
            return;
        }
        let mut key_buf = String::with_capacity(64);
        self.visit_children(0, self.root_edge_len, &mut key_buf, &mut f);
    }

    fn visit_children<F>(
        &self,
        child_start: usize,
        child_len: usize,
        key_buf: &mut String,
        f: &mut F,
    ) where
        F: FnMut(&str, &'a str),
    {
        for edge_idx in child_start..child_start + child_len {
            let code = decode_u32_le(self.edges[edge_idx]);
            let ch = char::from_u32(code).expect("frozen trie edge char");
            let saved_len = key_buf.len();
            key_buf.push(ch);

            let node = self.nodes[edge_idx + 1];
            let val_packed = decode_u32_le([node[0], node[1], node[2], node[3]]);
            let meta = decode_u32_le([node[4], node[5], node[6], node[7]]);

            if (meta & NODE_TAIL_FLAG) != 0 {
                key_buf.push_str(self.node_tail(meta));
                if let Some(val) = self.node_val(val_packed) {
                    f(key_buf.as_str(), val);
                }
            } else {
                if let Some(val) = self.node_val(val_packed) {
                    f(key_buf.as_str(), val);
                }
                let next_len = ((meta >> 20) & MAX_CHILD_LEN as u32) as usize;
                if next_len > 0 {
                    let next_start = (meta & MAX_CHILD_START) as usize;
                    self.visit_children(next_start, next_len, key_buf, f);
                }
            }
            key_buf.truncate(saved_len);
        }
    }

    pub fn write_words_csv<W: io::Write>(&self, writer: &mut W) -> io::Result<()> {
        let mut err: Option<io::Error> = None;
        self.for_each_entry(|word, reading| {
            if err.is_some() {
                return;
            }
            if let Err(write_err) = write_csv_pair(writer, word, reading) {
                err = Some(write_err);
            }
        });
        match err {
            Some(write_err) => Err(write_err),
            None => Ok(()),
        }
    }

    pub fn byte_size(&self) -> usize {
        self.cjk_roots.len() * 2
            + self.nodes.len() * 8
            + self.edges.len() * 4
            + self.tail_arena.len()
            + self.arena.len()
    }
}

#[derive(Clone, Copy)]
pub struct FrozenBundle<'a> {
    pub chars: FrozenCharDict<'a>,
    pub words: FrozenWordTrie<'a>,
}

impl<'a> FrozenBundle<'a> {
    pub fn from_bytes(bytes: &'a [u8]) -> Self {
        assert!(bytes.len() >= BUNDLE_HEADER_LEN, "frozen bundle too small");
        assert_eq!(&bytes[0..8], MAGIC_BUNDLE, "invalid frozen bundle magic");

        let char_cjk_off = read_u32(bytes, 8) as usize;
        let char_extra_off = read_u32(bytes, 12) as usize;
        let char_extra_count = read_u32(bytes, 16) as usize;
        let char_idx_off = read_u32(bytes, 20) as usize;
        let char_idx_count = read_u32(bytes, 24) as usize;
        let char_arena_off = read_u32(bytes, 28) as usize;
        let char_arena_len = read_u32(bytes, 32) as usize;
        let char_bmp_mask = u64::from(read_u32(bytes, 36)) | (u64::from(read_u32(bytes, 40)) << 32);

        let word_roots_off = read_u32(bytes, 44) as usize;
        let word_root_edge_len = read_u32(bytes, 48) as usize;
        let word_nodes_off = read_u32(bytes, 52) as usize;
        let word_nodes_count = read_u32(bytes, 56) as usize;
        let word_edges_off = read_u32(bytes, 60) as usize;
        let word_edges_count = read_u32(bytes, 64) as usize;
        let word_tail_arena_off = read_u32(bytes, 68) as usize;
        let word_tail_arena_len = read_u32(bytes, 72) as usize;
        let word_arena_off = read_u32(bytes, 76) as usize;
        let word_arena_len = read_u32(bytes, 80) as usize;

        let char_arena =
            std::str::from_utf8(&bytes[char_arena_off..char_arena_off + char_arena_len])
                .expect("frozen char arena UTF-8");
        let word_tail_arena = std::str::from_utf8(
            &bytes[word_tail_arena_off..word_tail_arena_off + word_tail_arena_len],
        )
        .expect("frozen word tail arena UTF-8");
        let word_arena =
            std::str::from_utf8(&bytes[word_arena_off..word_arena_off + word_arena_len])
                .expect("frozen word arena UTF-8");

        let (char_cjk, rem) = bytes[char_cjk_off..char_cjk_off + CJK_LEN * 2].as_chunks::<2>();
        debug_assert!(rem.is_empty());
        let (char_extra, rem) =
            bytes[char_extra_off..char_extra_off + char_extra_count * 6].as_chunks::<6>();
        debug_assert!(rem.is_empty());
        let (char_idx, rem) =
            bytes[char_idx_off..char_idx_off + char_idx_count * 8].as_chunks::<8>();
        debug_assert!(rem.is_empty());

        let mut ascii_mask = 0u128;
        for entry in char_extra {
            let code = decode_u32_le([entry[0], entry[1], entry[2], entry[3]]);
            if code >= 128 {
                break;
            }
            ascii_mask |= 1u128 << code;
        }

        let (word_roots, rem) =
            bytes[word_roots_off..word_roots_off + CJK_LEN * 2].as_chunks::<2>();
        debug_assert!(rem.is_empty());
        let (word_nodes, rem) =
            bytes[word_nodes_off..word_nodes_off + word_nodes_count * 8].as_chunks::<8>();
        debug_assert!(rem.is_empty());
        let (word_edges, rem) =
            bytes[word_edges_off..word_edges_off + word_edges_count * 4].as_chunks::<4>();
        debug_assert!(rem.is_empty());

        let chars = FrozenCharDict {
            cjk: char_cjk,
            extra: char_extra,
            readings_idx: char_idx,
            arena: char_arena,
            ascii_mask,
            bmp_page_mask: char_bmp_mask,
        };
        let words = FrozenWordTrie {
            cjk_roots: word_roots,
            root_edge_len: word_root_edge_len,
            nodes: word_nodes,
            edges: word_edges,
            tail_arena: word_tail_arena,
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
    while !buf.len().is_multiple_of(4) {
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

    // 1. Build lossless interned char readings + CJK table + sorted non-CJK array.
    let mut char_reading_intern: HashMap<&str, u16> = HashMap::new();
    let mut char_readings_idx: Vec<(u32, u8, u8, u8)> = Vec::new();
    let mut char_arena = String::new();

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
        let reading_id = if let Some(&id) = char_reading_intern.get(raw_pinyin) {
            id
        } else {
            let first = normalize_first_reading(raw_pinyin);
            let raw_len = u8::try_from(raw_pinyin.len()).expect("char raw reading exceeded u8");
            let first_len = u8::try_from(first.len()).expect("char normalized reading exceeded u8");
            let raw_off = u32::try_from(char_arena.len()).expect("char arena overflow");
            char_arena.push_str(raw_pinyin);
            let first_delta = if let Some(pos) = raw_pinyin.find(first.as_str()) {
                u8::try_from(pos).expect("first reading offset exceeded u8")
            } else {
                char_arena.push_str(&first);
                raw_len
            };
            let id =
                u16::try_from(char_readings_idx.len()).expect("char unique readings exceeded u16");
            assert!(id != EMPTY_CHAR_ID);
            char_readings_idx.push((raw_off, raw_len, first_delta, first_len));
            char_reading_intern.insert(raw_pinyin, id);
            id
        };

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

    extra_chars.sort_unstable_by_key(|&(code, _)| code);
    let mut char_bmp_mask = 0u64;
    for &(code, _) in &extra_chars {
        if code < 0x1_0000 {
            char_bmp_mask |= 1u64 << (code >> 10);
        }
    }

    // 2. Build interned tail-compressed flat frozen word trie.
    let mut word_val_intern: HashMap<String, (u32, u8)> = HashMap::new();
    let mut word_arena = String::new();
    let mut dedup_words: HashMap<&str, (u32, u8)> = HashMap::with_capacity(word_rows.len());

    for (word, raw_pinyin) in word_rows {
        if word.is_empty() {
            continue;
        }
        let reading = normalize_first_reading(raw_pinyin);
        let span = if let Some(&existing) = word_val_intern.get(&reading) {
            existing
        } else {
            let off = u32::try_from(word_arena.len()).expect("word value arena overflow");
            assert!(
                off <= MAX_VAL_OFF,
                "word value arena exceeded 24-bit offset limit"
            );
            let len = u8::try_from(reading.len()).expect("word reading len exceeded u8");
            assert!(
                len != EMPTY_VAL_LEN,
                "word reading len collided with EMPTY_VAL_LEN"
            );
            word_arena.push_str(&reading);
            let span = (off, len);
            word_val_intern.insert(reading, span);
            span
        };
        dedup_words.insert(word, span);
    }

    let mut sorted_words: Vec<(&str, (u32, u8))> = dedup_words.into_iter().collect();
    sorted_words.sort_unstable_by(|a, b| a.0.cmp(b.0));

    let estimated = sorted_words.len() + sorted_words.len() / 4 + 1;
    let mut nodes: Vec<(u32, u32)> = Vec::with_capacity(estimated);
    let mut edges: Vec<u32> = Vec::with_capacity(estimated);
    let mut tail_intern: HashMap<&str, (u32, u8)> = HashMap::new();
    let mut tail_arena = String::new();
    nodes.push((EMPTY_VAL_PACKED, 0));

    let mut root_edge_len = 0u32;
    let mut queue: Vec<(u32, usize, usize, usize)> = Vec::with_capacity(estimated);
    if !sorted_words.is_empty() {
        queue.push((0, 0, sorted_words.len(), 0));
    }
    let mut head = 0usize;
    while head < queue.len() {
        let (node_idx, mut lo, hi, byte_offset) = queue[head];
        head += 1;

        if node_idx != 0 && hi - lo == 1 {
            let (word, (val_off, val_len)) = sorted_words[lo];
            if word.len() > byte_offset {
                let tail = &word[byte_offset..];
                if tail.len() <= MAX_TAIL_LEN {
                    let (tail_off, tail_len) = if let Some(&existing) = tail_intern.get(tail) {
                        existing
                    } else {
                        let off = u32::try_from(tail_arena.len()).expect("tail arena overflow");
                        assert!(
                            off <= MAX_TAIL_OFF,
                            "frozen trie tail arena exceeded 23-bit offset limit"
                        );
                        let len = u8::try_from(tail.len()).expect("tail len exceeded u8");
                        tail_arena.push_str(tail);
                        let span = (off, len);
                        tail_intern.insert(tail, span);
                        span
                    };
                    nodes[node_idx as usize] = (
                        pack_node_val(val_off, val_len),
                        NODE_TAIL_FLAG | (u32::from(tail_len) << 23) | tail_off,
                    );
                    continue;
                }
            }
        }

        if sorted_words[lo].0.len() == byte_offset {
            let (val_off, val_len) = sorted_words[lo].1;
            nodes[node_idx as usize].0 = pack_node_val(val_off, val_len);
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
            debug_assert_eq!(child_idx as usize, edges.len() + 1);
            nodes.push((EMPTY_VAL_PACKED, 0));
            edges.push(ch as u32);
            queue.push((child_idx, i, group_end, next_offset));
            i = group_end;
        }

        let child_len = edges.len() - child_start as usize;
        if node_idx == 0 {
            assert_eq!(child_start, 0);
            root_edge_len = u32::try_from(child_len).expect("frozen trie root edge len overflow");
            assert!(
                root_edge_len < u32::from(EMPTY_ROOT_NODE),
                "frozen trie root edge len exceeded u16 limit"
            );
            nodes[0].1 = 0;
        } else if child_len == 0 {
            nodes[node_idx as usize].1 = 0;
        } else {
            assert!(
                child_start <= MAX_CHILD_START,
                "frozen trie child_start exceeded 20-bit limit"
            );
            assert!(
                child_len <= MAX_CHILD_LEN,
                "frozen trie child_len exceeded 11-bit limit"
            );
            nodes[node_idx as usize].1 = ((child_len as u32) << 20) | child_start;
        }
    }

    let mut word_cjk_roots = vec![EMPTY_ROOT_NODE; CJK_LEN];
    for (edge_idx, &code) in edges[..root_edge_len as usize].iter().enumerate() {
        if (CJK_START..=CJK_END).contains(&code) {
            word_cjk_roots[(code - CJK_START) as usize] = (edge_idx + 1) as u16;
        }
    }

    // 3. Serialize bundle with 4-byte aligned sections.
    let mut out = Vec::with_capacity(
        BUNDLE_HEADER_LEN
            + CJK_LEN * 2
            + extra_chars.len() * 6
            + char_readings_idx.len() * 8
            + char_arena.len()
            + CJK_LEN * 2
            + nodes.len() * 8
            + edges.len() * 4
            + tail_arena.len()
            + word_arena.len()
            + 64,
    );
    out.extend_from_slice(&[0u8; BUNDLE_HEADER_LEN]);

    pad4(&mut out);
    let char_cjk_off = u32::try_from(out.len()).unwrap();
    for id in cjk_chars {
        push_u16(&mut out, id);
    }

    pad4(&mut out);
    let char_extra_off = u32::try_from(out.len()).unwrap();
    for (code, id) in &extra_chars {
        push_u32(&mut out, *code);
        push_u16(&mut out, *id);
    }

    pad4(&mut out);
    let char_idx_off = u32::try_from(out.len()).unwrap();
    for &(raw_off, raw_len, first_delta, first_len) in &char_readings_idx {
        push_u32(&mut out, raw_off);
        out.push(raw_len);
        out.push(first_delta);
        out.push(first_len);
        out.push(0);
    }

    pad4(&mut out);
    let char_arena_off = u32::try_from(out.len()).unwrap();
    out.extend_from_slice(char_arena.as_bytes());

    pad4(&mut out);
    let word_roots_off = u32::try_from(out.len()).unwrap();
    for root in word_cjk_roots {
        push_u16(&mut out, root);
    }

    pad4(&mut out);
    let word_nodes_off = u32::try_from(out.len()).unwrap();
    for &(val_packed, meta) in &nodes {
        push_u32(&mut out, val_packed);
        push_u32(&mut out, meta);
    }

    pad4(&mut out);
    let word_edges_off = u32::try_from(out.len()).unwrap();
    for &ch in &edges {
        push_u32(&mut out, ch);
    }

    pad4(&mut out);
    let word_tail_arena_off = u32::try_from(out.len()).unwrap();
    out.extend_from_slice(tail_arena.as_bytes());

    pad4(&mut out);
    let word_arena_off = u32::try_from(out.len()).unwrap();
    out.extend_from_slice(word_arena.as_bytes());

    // Write header.
    out[0..8].copy_from_slice(MAGIC_BUNDLE);
    let header_vals: [u32; 19] = [
        char_cjk_off,
        char_extra_off,
        u32::try_from(extra_chars.len()).unwrap(),
        char_idx_off,
        u32::try_from(char_readings_idx.len()).unwrap(),
        char_arena_off,
        u32::try_from(char_arena.len()).unwrap(),
        char_bmp_mask as u32,
        (char_bmp_mask >> 32) as u32,
        word_roots_off,
        root_edge_len,
        word_nodes_off,
        u32::try_from(nodes.len()).unwrap(),
        word_edges_off,
        u32::try_from(edges.len()).unwrap(),
        word_tail_arena_off,
        u32::try_from(tail_arena.len()).unwrap(),
        word_arena_off,
        u32::try_from(word_arena.len()).unwrap(),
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
        let mapping = "〇,|ling|yuan|\n葛,|ge|\n优,|YOU|you2|\n𰻞,|bian|\n";
        let words = "葛,singleton\n葛优,ge you\n葛优躺沙发,ge you tang sha fa\n𰻞优,bian you\n䗖𬟽,di dong\n";

        let bundle_bytes = build_frozen_bundle_bytes(mapping, words);
        let bundle = FrozenBundle::from_bytes(&bundle_bytes);
        assert_eq!(bundle.chars.get('〇'), Some("ling"));
        assert_eq!(bundle.chars.get('葛'), Some("ge"));
        assert_eq!(bundle.chars.get('优'), Some("you"));
        assert_eq!(bundle.chars.get('𰻞'), Some("bian"));
        assert_eq!(bundle.chars.get(' '), Some(""));
        assert_eq!(bundle.chars.get('未'), None);
        assert_eq!(bundle.chars.get(','), None);
        assert_eq!(bundle.chars.get('，'), None);
        assert!(bundle.chars.contains_char('〇'));
        assert!(bundle.chars.contains_char('葛'));
        assert!(bundle.chars.contains_char(' '));
        assert!(!bundle.chars.contains_char('未'));
        assert!(!bundle.chars.contains_char(','));
        assert!(!bundle.chars.contains_char('，'));

        let mut unaligned = vec![0u8; 1 + bundle_bytes.len()];
        unaligned[1..].copy_from_slice(&bundle_bytes);
        let unaligned_bundle = FrozenBundle::from_bytes(&unaligned[1..]);
        assert_eq!(unaligned_bundle.chars.get('葛'), Some("ge"));
        assert_eq!(unaligned_bundle.chars.get('优'), Some("you"));

        let mut derived_chars: HashMap<char, &str> = HashMap::new();
        unaligned_bundle.chars.for_each_raw_entry(|ch, raw| {
            assert!(derived_chars.insert(ch, raw).is_none());
        });
        assert_eq!(derived_chars.get(&'〇'), Some(&"|ling|yuan|"));
        assert_eq!(derived_chars.get(&'葛'), Some(&"|ge|"));
        assert_eq!(derived_chars.get(&'优'), Some(&"|YOU|you2|"));
        assert_eq!(derived_chars.get(&'𰻞'), Some(&"|bian|"));
        assert_eq!(derived_chars.get(&' '), Some(&" "));
        assert_eq!(derived_chars.len(), 5);

        let mut derived_words: Vec<(String, &str)> = Vec::new();
        unaligned_bundle
            .words
            .for_each_entry(|w, p| derived_words.push((w.to_string(), p)));
        assert_eq!(
            derived_words,
            vec![
                ("䗖𬟽".to_string(), "di dong"),
                ("葛".to_string(), "singleton"),
                ("葛优".to_string(), "ge you"),
                ("葛优躺沙发".to_string(), "ge you tang sha fa"),
                ("𰻞优".to_string(), "bian you"),
            ]
        );

        let hash_bytes = build_frozen_word_hash_bytes(words);
        let word_hash = FrozenWordHash::from_bytes(&hash_bytes);

        for probe in [
            "葛优躺沙发吗",
            "葛优躺沙",
            "葛优躺着",
            "葛优啊",
            "葛啊",
            "𰻞优",
            "𰻞啊",
            "𰻞",
            "䗖𬟽",
            "䗖",
            "未知",
        ] {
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
        let probe: Vec<char> = "葛优躺沙发吗".chars().collect();
        assert_eq!(
            bundle.words.longest_match_slice(&probe, |&c| Some(c)),
            Some((5, "ge you tang sha fa"))
        );
        // Interrupted mid-tail (extract returning None) must fall back to ancestor match.
        let interrupted = [
            Some('葛'),
            Some('优'),
            Some('躺'),
            Some('沙'),
            None,
            Some('发'),
        ];
        assert_eq!(
            bundle.words.longest_match_slice(&interrupted, |&item| item),
            Some((2, "ge you"))
        );
    }

    #[test]
    fn frozen_bundle_handles_empty_and_long_tail_and_csv_escaping() {
        let empty_bytes = build_frozen_bundle_bytes("", "");
        let empty = FrozenBundle::from_bytes(&empty_bytes);
        assert_eq!(empty.chars.get(' '), Some(""));
        assert_eq!(empty.chars.get('葛'), None);
        assert_eq!(empty.words.longest_match_slice(&['葛'], |&c| Some(c)), None);
        let mut word_count = 0usize;
        empty.words.for_each_entry(|_, _| word_count += 1);
        assert_eq!(word_count, 0);

        let mut csv_out = Vec::new();
        empty.chars.write_mapping_csv(&mut csv_out).unwrap();
        assert_eq!(String::from_utf8(csv_out).unwrap(), "\" \",\" \"\n");

        let mut escaped = Vec::new();
        write_csv_pair(&mut escaped, "a,b", "c\"d").unwrap();
        write_csv_pair(&mut escaped, "k", "").unwrap();
        assert_eq!(
            String::from_utf8(escaped).unwrap(),
            "\"a,b\",\"c\"\"d\"\nk,\"\"\n"
        );

        // Single word longer than 255-byte tail limit must fall back cleanly to normal nodes.
        let long_word = "汉".repeat(100);
        let long_csv = format!("{long_word},han\n");
        let long_bytes = build_frozen_bundle_bytes("", &long_csv);
        let long_bundle = FrozenBundle::from_bytes(&long_bytes);
        let probe: Vec<char> = long_word.chars().collect();
        assert_eq!(
            long_bundle.words.longest_match_slice(&probe, |&c| Some(c)),
            Some((100, "han"))
        );
        let mut derived = Vec::new();
        long_bundle
            .words
            .for_each_entry(|w, p| derived.push((w.to_string(), p)));
        assert_eq!(derived, vec![(long_word, "han")]);
    }

    #[test]
    fn real_csv_roundtrip_derives_exact_rows() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mapping_csv = std::fs::read_to_string(manifest_dir.join("sql/data/pinyin_mapping.csv"))
            .expect("read sql/data/pinyin_mapping.csv");
        let words_csv = std::fs::read_to_string(manifest_dir.join("sql/data/pinyin_words.csv"))
            .expect("read sql/data/pinyin_words.csv");

        let bundle_bytes = build_frozen_bundle_bytes(&mapping_csv, &words_csv);
        let bundle = FrozenBundle::from_bytes(&bundle_bytes);

        let mut expected_mapping: HashMap<char, &str> = HashMap::new();
        for (k, v) in parse_csv_pairs(&mapping_csv) {
            let mut chars = k.chars();
            let ch = chars.next().expect("mapping key char");
            assert!(chars.next().is_none(), "single char key expected");
            expected_mapping.insert(ch, v);
        }
        expected_mapping.entry(' ').or_insert(" ");

        let mut derived_mapping: HashMap<char, &str> = HashMap::new();
        bundle.chars.for_each_raw_entry(|ch, raw| {
            assert!(
                derived_mapping.insert(ch, raw).is_none(),
                "duplicate char in derived mapping: {ch:?}"
            );
        });
        assert_eq!(derived_mapping.len(), expected_mapping.len());
        assert_eq!(derived_mapping, expected_mapping);

        let mut expected_words: Vec<(&str, &str)> = parse_csv_pairs(&words_csv);
        expected_words.sort_unstable_by(|a, b| a.0.cmp(b.0));

        let mut derived_words: Vec<(String, &str)> = Vec::with_capacity(expected_words.len());
        bundle.words.for_each_entry(|word, reading| {
            derived_words.push((word.to_string(), reading));
        });
        assert_eq!(derived_words.len(), expected_words.len());
        for ((dw, dr), (ew, er)) in derived_words.iter().zip(expected_words.iter()) {
            assert_eq!(dw.as_str(), *ew);
            assert_eq!(*dr, *er);
        }

        // Compact lossless bundle must stay smaller than the raw mapping + words CSVs.
        assert!(
            bundle_bytes.len() < mapping_csv.len() + words_csv.len(),
            "bundle {} B was not smaller than raw CSVs {} B",
            bundle_bytes.len(),
            mapping_csv.len() + words_csv.len()
        );
    }
}
