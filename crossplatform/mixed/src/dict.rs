//! Compact binary dictionary: kana trie (BFS layout, children contiguous and
//! sorted), per-node entry ranges, surface string pool, POS connection matrix
//! and English word ranks.

use crate::pack;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

const MAGIC: &[u8; 8] = b"JPKDICT2";
const MAGIC4: &[u8; 8] = b"JPKDICT4";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub lid: u16,
    pub rid: u16,
    pub cost: i16,
    pub surf_len: u16,
    pub surf_off: u32,
    /// Dense id of the surface string (shared by all readings/POS).
    pub sid: u32,
}

pub struct Dict {
    pub alphabet: Vec<char>,
    kana_code: Vec<u16>,
    other_code: HashMap<char, u16>,
    pub first_child: Vec<u32>,
    pub n_child: Vec<u16>,
    pub label: Vec<u16>,
    pub parent: Vec<u32>,
    /// len = nodes + 1
    pub entry_start: Vec<u32>,
    pub entries: Vec<Entry>,
    pub surfaces: Vec<u8>,
    pub n_surfaces: u32,
    pub conn_n: usize,
    pub conn: Vec<i16>,
    pub en_words: Vec<String>,
    /// lowercase word -> rank (0 = most frequent)
    pub english: HashMap<String, u32>,
}

impl Dict {
    #[allow(clippy::too_many_arguments)]
    pub fn from_parts(
        alphabet: Vec<char>,
        first_child: Vec<u32>,
        n_child: Vec<u16>,
        label: Vec<u16>,
        entry_start: Vec<u32>,
        entries: Vec<Entry>,
        surfaces: Vec<u8>,
        conn_n: usize,
        conn: Vec<i16>,
        en_words: Vec<String>,
    ) -> Dict {
        let mut kana_code = vec![0u16; 0x100];
        let mut other_code = HashMap::new();
        for (i, &c) in alphabet.iter().enumerate() {
            let code = (i + 1) as u16;
            let u = c as u32;
            if (0x3000..0x3100).contains(&u) {
                kana_code[(u - 0x3000) as usize] = code;
            } else {
                other_code.insert(c, code);
            }
        }
        let mut parent = vec![u32::MAX; label.len()];
        for node in 0..label.len() {
            let f = first_child[node] as usize;
            for ch in f..f + n_child[node] as usize {
                parent[ch] = node as u32;
            }
        }
        let n_surfaces = entries.iter().map(|e| e.sid + 1).max().unwrap_or(0);
        let english = en_words
            .iter()
            .enumerate()
            .map(|(i, w)| (w.clone(), i as u32))
            .collect();
        Dict {
            alphabet,
            kana_code,
            other_code,
            first_child,
            n_child,
            label,
            parent,
            entry_start,
            entries,
            surfaces,
            n_surfaces,
            conn_n,
            conn,
            en_words,
            english,
        }
    }

    #[inline]
    pub fn code(&self, c: char) -> u16 {
        let u = c as u32;
        if (0x3000..0x3100).contains(&u) {
            self.kana_code[(u - 0x3000) as usize]
        } else {
            *self.other_code.get(&c).unwrap_or(&0)
        }
    }

    #[inline]
    pub fn child(&self, node: u32, code: u16) -> Option<u32> {
        if code == 0 {
            return None;
        }
        let f = self.first_child[node as usize] as usize;
        let n = self.n_child[node as usize] as usize;
        let labels = &self.label[f..f + n];
        // Small fan-out: linear scan beats binary search.
        if n <= 8 {
            labels.iter().position(|&l| l == code).map(|i| (f + i) as u32)
        } else {
            labels.binary_search(&code).ok().map(|i| (f + i) as u32)
        }
    }

    #[inline]
    pub fn entries(&self, node: u32) -> &[Entry] {
        let a = self.entry_start[node as usize] as usize;
        let b = self.entry_start[node as usize + 1] as usize;
        &self.entries[a..b]
    }

    #[inline]
    pub fn entry_index_range(&self, node: u32) -> (u32, u32) {
        (self.entry_start[node as usize], self.entry_start[node as usize + 1])
    }

    #[inline]
    pub fn surface(&self, e: &Entry) -> &str {
        let a = e.surf_off as usize;
        // Surfaces are written from valid &str in the builder.
        std::str::from_utf8(&self.surfaces[a..a + e.surf_len as usize]).unwrap_or("")
    }

    #[inline]
    pub fn conn(&self, rid: u16, lid: u16) -> i32 {
        self.conn[rid as usize * self.conn_n + lid as usize] as i32
    }

    pub fn reading(&self, mut node: u32) -> String {
        let mut cs = Vec::new();
        while node != 0 && node != u32::MAX {
            cs.push(self.alphabet[self.label[node as usize] as usize - 1]);
            node = self.parent[node as usize];
        }
        cs.iter().rev().collect()
    }

    pub fn node_count(&self) -> usize {
        self.label.len()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        fs::write(path, self.encode().0)
    }

    /// Compact format (JPKDICT4). Everything is a varint, and frequent values
    /// are renumbered by how often they occur so that they fit in one byte.
    /// Nothing that can be recomputed at load time is stored.
    /// - trie, per node: one byte holding the child count and entry count
    ///   (both < 15, else followed by a varint), then the label's rank.
    ///   first_child is a running sum of child counts (BFS layout);
    /// - entries, per node in order: the rank of its (lid, rid) pair; the cost
    ///   (the first one in a node as is, the rest as the gap from the previous
    ///   one, since they are sorted by cost); the surface id (0 = the next new
    ///   surface, else sid + 1);
    /// - a new surface is written right after the entry that first uses it,
    ///   relative to that entry's reading: "same as the reading", "katakana of
    ///   the reading", or the characters that differ (as ranks) plus how many
    ///   trailing characters it shares with the reading (食べる / たべる);
    /// - connection costs as the difference from the previous cost in the row.
    ///
    /// Returns the bytes and the size of each section.
    pub fn encode(&self) -> (Vec<u8>, Vec<(&'static str, usize)>) {
        let mut o = Vec::with_capacity(32 << 20);
        let mut sizes: Vec<(&'static str, usize)> = Vec::new();
        let mark = |o: &Vec<u8>, name: &'static str, sizes: &mut Vec<(&'static str, usize)>| {
            let before: usize = sizes.iter().map(|s| s.1).sum();
            sizes.push((name, o.len() - before));
        };
        o.extend_from_slice(MAGIC4);
        pack::put(&mut o, self.alphabet.len() as u64);
        for &c in &self.alphabet {
            pack::put(&mut o, c as u64);
        }

        let n = self.label.len();
        let (labels, label_rank) = by_frequency(self.label.iter().copied());
        put_table(&mut o, &labels, |o, &x| pack::put(o, x as u64));
        pack::put(&mut o, n as u64);
        for i in 0..n {
            let nc = self.n_child[i] as u64;
            let ne = (self.entry_start[i + 1] - self.entry_start[i]) as u64;
            o.push((nc.min(15) | ne.min(15) << 4) as u8);
            if nc >= 15 {
                pack::put(&mut o, nc - 15);
            }
            if ne >= 15 {
                pack::put(&mut o, ne - 15);
            }
            pack::put(&mut o, label_rank[&self.label[i]] as u64);
        }
        mark(&o, "trie", &mut sizes);

        // Decide how each new surface is written before writing anything, so
        // the characters it needs can be ranked first.
        let mut forms: Vec<Option<Form>> = vec![None; self.entries.len()];
        let mut next_sid = 0u32;
        for node in 0..n as u32 {
            let (a, b) = self.entry_index_range(node);
            if a == b {
                continue;
            }
            let reading: Vec<char> = self.reading(node).chars().collect();
            for ei in a..b {
                let e = &self.entries[ei as usize];
                if e.sid == next_sid {
                    forms[ei as usize] = Some(Form::of(self.surface(e), &reading));
                    next_sid += 1;
                } else {
                    assert!(e.sid < next_sid, "surface ids must appear in order");
                }
            }
        }
        let (chars, char_rank) = by_frequency(forms.iter().flatten().flat_map(|f| f.head.iter().copied()));
        let (pairs, pair_rank) = by_frequency(self.entries.iter().map(|e| (e.lid, e.rid)));
        put_table(&mut o, &chars, |o, &c| pack::put(o, c as u64));
        put_table(&mut o, &pairs, |o, &(l, r)| {
            pack::put(o, l as u64);
            pack::put_i(o, r as i64 - l as i64);
        });
        mark(&o, "tables", &mut sizes);

        pack::put(&mut o, self.entries.len() as u64);
        let mut next_sid = 0u32;
        let mut surf_bytes = 0;
        for node in 0..n as u32 {
            let (a, b) = self.entry_index_range(node);
            for ei in a..b {
                let e = &self.entries[ei as usize];
                pack::put(&mut o, pair_rank[&(e.lid, e.rid)] as u64);
                if ei == a {
                    pack::put(&mut o, e.cost as u16 as u64);
                } else {
                    pack::put_i(&mut o, e.cost as i64 - self.entries[ei as usize - 1].cost as i64);
                }
                if e.sid == next_sid {
                    pack::put(&mut o, 0);
                    next_sid += 1;
                    let at = o.len();
                    forms[ei as usize].as_ref().unwrap().write(&mut o, &char_rank);
                    surf_bytes += o.len() - at;
                } else {
                    pack::put(&mut o, e.sid as u64 + 1);
                }
            }
        }
        mark(&o, "entries", &mut sizes);
        // Report surfaces separately even though they sit inside the entries.
        sizes.last_mut().unwrap().1 -= surf_bytes;
        sizes.push(("surfaces", surf_bytes));

        encode_conn(&mut o, &self.conn, self.conn_n);
        mark(&o, "connection", &mut sizes);

        let en = self.en_words.join("\n");
        pack::put(&mut o, en.len() as u64);
        o.extend_from_slice(en.as_bytes());
        mark(&o, "english", &mut sizes);
        (o, sizes)
    }

    fn decode(buf: &[u8]) -> io::Result<Dict> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "corrupt dictionary");
        let mut r = pack::Rd::new(buf, 8);
        let na = r.get()? as usize;
        let mut alphabet = Vec::with_capacity(na);
        for _ in 0..na {
            alphabet.push(char::from_u32(r.get()? as u32).unwrap_or('\u{FFFD}'));
        }

        let labels = get_table(&mut r, |r| Ok(r.get()? as u16))?;
        let n = r.get()? as usize;
        let mut first_child = Vec::with_capacity(n);
        let mut n_child = Vec::with_capacity(n);
        let mut label = Vec::with_capacity(n);
        let mut entry_start = Vec::with_capacity(n + 1);
        let mut parent = vec![u32::MAX; n];
        let (mut next_child, mut next_entry) = (1u32, 0u32);
        for node in 0..n {
            let h = *r.bytes(1)?.first().unwrap() as u32;
            let (mut nc, mut ne) = (h & 15, h >> 4);
            if nc == 15 {
                nc += r.get()? as u32;
            }
            if ne == 15 {
                ne += r.get()? as u32;
            }
            for c in next_child..next_child + nc {
                *parent.get_mut(c as usize).ok_or_else(bad)? = node as u32;
            }
            first_child.push(next_child);
            next_child += nc;
            n_child.push(nc as u16);
            label.push(*labels.get(r.get()? as usize).ok_or_else(bad)?);
            entry_start.push(next_entry);
            next_entry += ne;
        }
        entry_start.push(next_entry);

        let chars = get_table(&mut r, |r| char::from_u32(r.get()? as u32).ok_or_else(bad))?;
        let pairs = get_table(&mut r, |r| {
            let l = r.get()? as u16;
            Ok((l, (l as i64 + r.get_i()?) as u16))
        })?;

        let ne = r.get()? as usize;
        if ne != next_entry as usize {
            return Err(bad());
        }
        let mut entries = Vec::with_capacity(ne);
        let mut surfaces = Vec::with_capacity(16 << 20);
        let mut span: Vec<(u32, u16)> = Vec::new();
        let mut reading = Vec::new();
        let mut text = String::new();
        for node in 0..n {
            let (a, b) = (entry_start[node], entry_start[node + 1]);
            let mut have_reading = false;
            let mut cost = 0i16;
            for ei in a..b {
                let &(lid, rid) = pairs.get(r.get()? as usize).ok_or_else(bad)?;
                cost = if ei == a { r.get()? as u16 as i16 } else { (cost as i64 + r.get_i()?) as i16 };
                let sid = match r.get()? {
                    0 => {
                        if !have_reading {
                            reading.clear();
                            let mut x = node as u32;
                            while x != 0 && x != u32::MAX {
                                reading.push(alphabet[label[x as usize] as usize - 1]);
                                x = parent[x as usize];
                            }
                            reading.reverse();
                            have_reading = true;
                        }
                        text.clear();
                        Form::read(&mut r, &reading, &chars, &mut text)?;
                        span.push((surfaces.len() as u32, text.len() as u16));
                        surfaces.extend_from_slice(text.as_bytes());
                        span.len() as u32 - 1
                    }
                    s => (s - 1) as u32,
                };
                let &(surf_off, surf_len) = span.get(sid as usize).ok_or_else(bad)?;
                entries.push(Entry { lid, rid, cost, surf_len, surf_off, sid });
            }
        }

        let (conn, conn_n) = decode_conn(&mut r)?;
        let el = r.get()? as usize;
        let en = String::from_utf8_lossy(r.bytes(el)?).into_owned();
        let en_words = en.split('\n').filter(|s| !s.is_empty()).map(String::from).collect();
        Ok(Dict::from_parts(alphabet, first_child, n_child, label, entry_start, entries, surfaces, conn_n, conn, en_words))
    }


    pub fn load(path: &Path) -> io::Result<Dict> {
        Dict::load_bytes(&fs::read(path)?)
    }

    /// Reads either format: compact JPKDICT4, or the older fixed-width JPKDICT2.
    pub fn load_bytes(buf: &[u8]) -> io::Result<Dict> {
        if buf.len() >= 8 && &buf[..8] == MAGIC4 {
            return Dict::decode(buf);
        }
        if buf.len() < 8 || &buf[..8] != MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not a JPK dictionary"));
        }
        let mut r = Reader { b: buf, p: 8 };
        let alphabet: Vec<char> = r
            .u32s()?
            .into_iter()
            .map(|u| char::from_u32(u).unwrap_or('\u{FFFD}'))
            .collect();
        let first_child = r.u32s()?;
        let n_child = r.u16s()?;
        let label = r.u16s()?;
        let entry_start = r.u32s()?;
        let lid = r.u16s()?;
        let rid = r.u16s()?;
        let cost = r.u16s()?;
        let slen = r.u16s()?;
        let soff = r.u32s()?;
        let sid = r.u32s()?;
        let entries = (0..lid.len())
            .map(|i| Entry {
                lid: lid[i],
                rid: rid[i],
                cost: cost[i] as i16,
                surf_len: slen[i],
                surf_off: soff[i],
                sid: sid[i],
            })
            .collect();
        let surfaces = r.bytes()?.to_vec();
        let conn_n = r.u32()? as usize;
        let conn = r.u16s()?.into_iter().map(|c| c as i16).collect();
        let en = String::from_utf8_lossy(r.bytes()?).into_owned();
        let en_words = en.split('\n').filter(|s| !s.is_empty()).map(String::from).collect();
        Ok(Dict::from_parts(
            alphabet,
            first_child,
            n_child,
            label,
            entry_start,
            entries,
            surfaces,
            conn_n,
            conn,
            en_words,
        ))
    }
}

/// How a surface is written, relative to the reading of its entry.
#[derive(Clone)]
struct Form {
    /// 0 = spelled out, 1 = same as the reading, 2 = katakana of the reading.
    kind: u8,
    /// Characters spelled out (all of them, or those before `tail`).
    head: Vec<char>,
    /// Trailing characters shared with the reading.
    tail: usize,
}

fn katakana(c: char) -> char {
    if ('\u{3041}'..='\u{3096}').contains(&c) {
        char::from_u32(c as u32 + 0x60).unwrap_or(c)
    } else {
        c
    }
}

impl Form {
    fn of(surface: &str, reading: &[char]) -> Form {
        let s: Vec<char> = surface.chars().collect();
        if s == reading {
            return Form { kind: 1, head: Vec::new(), tail: 0 };
        }
        if s.len() == reading.len() && s.iter().zip(reading).all(|(&a, &b)| a == katakana(b)) {
            return Form { kind: 2, head: Vec::new(), tail: 0 };
        }
        let mut tail = 0;
        while tail < s.len() && tail < reading.len() && s[s.len() - 1 - tail] == reading[reading.len() - 1 - tail] {
            tail += 1;
        }
        Form { kind: 0, head: s[..s.len() - tail].to_vec(), tail }
    }

    /// Header varint: low 2 bits 0 = spelled out, 1 = reading, 2 = katakana,
    /// 3 = spelled out + shared tail (its length follows); the rest is the
    /// number of characters spelled out, each written as its rank.
    fn write(&self, o: &mut Vec<u8>, rank: &HashMap<char, u32>) {
        let mode = if self.kind == 0 && self.tail > 0 { 3 } else { self.kind as u64 };
        pack::put(o, (self.head.len() as u64) << 2 | mode);
        if mode == 3 {
            pack::put(o, self.tail as u64);
        }
        for c in &self.head {
            pack::put(o, rank[c] as u64);
        }
    }

    fn read(r: &mut pack::Rd, reading: &[char], chars: &[char], out: &mut String) -> io::Result<()> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "corrupt dictionary surface");
        let h = r.get()?;
        let mode = h & 3;
        match mode {
            1 => out.extend(reading.iter()),
            2 => out.extend(reading.iter().map(|&c| katakana(c))),
            _ => {
                let tail = if mode == 3 { r.get()? as usize } else { 0 };
                for _ in 0..h >> 2 {
                    out.push(*chars.get(r.get()? as usize).ok_or_else(bad)?);
                }
                out.extend(reading.get(reading.len().checked_sub(tail).ok_or_else(bad)?..).ok_or_else(bad)?);
            }
        }
        Ok(())
    }
}

/// Connection costs, stored by column (one column = one left POS id). Many
/// columns are near copies of an earlier one, so each column is written
/// either on its own (each cost as the difference from the one before it) or
/// against its most similar earlier column: (run of equal costs, difference)
/// pairs, ending with the final run. Header varint: 0 = on its own, else the
/// distance back to the reference column.
fn encode_conn(o: &mut Vec<u8>, conn: &[i16], n: usize) {
    pack::put(o, n as u64);
    let cols: Vec<Vec<i16>> = (0..n).map(|j| (0..n).map(|i| conn[i * n + j]).collect()).collect();
    let (mut own, mut vs) = (Vec::new(), Vec::new());
    for (j, col) in cols.iter().enumerate() {
        own.clear();
        let mut prev = 0i64;
        for &c in col {
            pack::put_i(&mut own, c as i64 - prev);
            prev = c as i64;
        }
        let best = (0..j).max_by_key(|&k| (cols[k].iter().zip(col).filter(|(a, b)| a == b).count(), k));
        if let Some(k) = best {
            vs.clear();
            let mut run = 0u64;
            for (&c, &rc) in col.iter().zip(&cols[k]) {
                if c == rc {
                    run += 1;
                } else {
                    pack::put(&mut vs, run);
                    pack::put_i(&mut vs, c as i64 - rc as i64);
                    run = 0;
                }
            }
            pack::put(&mut vs, run);
            if vs.len() < own.len() {
                pack::put(o, (j - k) as u64);
                o.extend_from_slice(&vs);
                continue;
            }
        }
        pack::put(o, 0);
        o.extend_from_slice(&own);
    }
}

fn decode_conn(r: &mut pack::Rd) -> io::Result<(Vec<i16>, usize)> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "corrupt connection table");
    let n = r.get()? as usize;
    let mut cols: Vec<Vec<i16>> = Vec::with_capacity(n);
    for j in 0..n {
        let back = r.get()? as usize;
        let col = if back == 0 {
            let mut prev = 0i64;
            let mut col = Vec::with_capacity(n);
            for _ in 0..n {
                prev += r.get_i()?;
                col.push(prev as i16);
            }
            col
        } else {
            let mut col = cols.get(j.checked_sub(back).ok_or_else(bad)?).ok_or_else(bad)?.clone();
            let mut pos = 0;
            loop {
                pos += r.get()? as usize;
                if pos >= n {
                    break;
                }
                col[pos] = (col[pos] as i64 + r.get_i()?) as i16;
                pos += 1;
            }
            col
        };
        cols.push(col);
    }
    let mut conn = vec![0i16; n * n];
    for (j, col) in cols.iter().enumerate() {
        for (i, &c) in col.iter().enumerate() {
            conn[i * n + j] = c;
        }
    }
    Ok((conn, n))
}

/// Distinct values, most frequent first, and each value's rank. Ranks below
/// 128 take one byte as a varint.
fn by_frequency<T: Copy + Eq + Ord + std::hash::Hash>(items: impl Iterator<Item = T>) -> (Vec<T>, HashMap<T, u32>) {
    let mut count: HashMap<T, u32> = HashMap::new();
    for x in items {
        *count.entry(x).or_insert(0) += 1;
    }
    let mut order: Vec<T> = count.keys().copied().collect();
    order.sort_by(|a, b| count[b].cmp(&count[a]).then(a.cmp(b)));
    let rank = order.iter().enumerate().map(|(i, &x)| (x, i as u32)).collect();
    (order, rank)
}

fn put_table<T>(o: &mut Vec<u8>, items: &[T], mut put: impl FnMut(&mut Vec<u8>, &T)) {
    pack::put(o, items.len() as u64);
    for x in items {
        put(o, x);
    }
}

fn get_table<T>(r: &mut pack::Rd, mut get: impl FnMut(&mut pack::Rd) -> io::Result<T>) -> io::Result<Vec<T>> {
    let n = r.get()? as usize;
    let mut v = Vec::with_capacity(n.min(1 << 20));
    for _ in 0..n {
        v.push(get(r)?);
    }
    Ok(v)
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.p + n > self.b.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated dictionary"));
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u32s(&mut self) -> io::Result<Vec<u32>> {
        let n = self.u32()? as usize;
        Ok(self
            .take(n * 4)?
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect())
    }
    fn u16s(&mut self) -> io::Result<Vec<u16>> {
        let n = self.u32()? as usize;
        Ok(self
            .take(n * 2)?
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes(c.try_into().unwrap()))
            .collect())
    }
    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
}
