//! Builds the binary dictionary from Mozc's open-source dictionary text files
//! plus an English word-frequency list.

use crate::dict::{Dict, Entry};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::Path;

struct Row {
    key: Vec<u16>,
    cost: i16,
    lid: u16,
    rid: u16,
    surface: String,
}

pub fn build(raw: &Path, english_extra: Option<&Path>, english_block: Option<&Path>) -> io::Result<Dict> {
    // 1. Mozc dictionary rows: reading \t lid \t rid \t cost \t surface
    let mut text_rows: Vec<(String, u16, u16, i16, String)> = Vec::new();
    for i in 0..10 {
        let p = raw.join(format!("dictionary{:02}.txt", i));
        let text = fs::read_to_string(&p)?;
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 5 {
                continue;
            }
            let (Ok(lid), Ok(rid), Ok(cost)) = (f[1].parse(), f[2].parse(), f[3].parse::<i32>())
            else {
                continue;
            };
            text_rows.push((
                f[0].to_string(),
                lid,
                rid,
                cost.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                f[4].to_string(),
            ));
        }
    }

    // 2. Alphabet over reading characters.
    let mut set = BTreeSet::new();
    for r in &text_rows {
        set.extend(r.0.chars());
    }
    // Make sure romaji outputs always have a code.
    set.extend("ぁぃぅぇぉゃゅょゎっんー".chars());
    let alphabet: Vec<char> = set.into_iter().collect();
    let code: HashMap<char, u16> = alphabet
        .iter()
        .enumerate()
        .map(|(i, &c)| (c, (i + 1) as u16))
        .collect();

    let mut rows: Vec<Row> = text_rows
        .into_iter()
        .map(|(r, lid, rid, cost, surface)| Row {
            key: r.chars().map(|c| code[&c]).collect(),
            cost,
            lid,
            rid,
            surface,
        })
        .collect();
    rows.sort_by(|a, b| a.key.cmp(&b.key).then(a.cost.cmp(&b.cost)));

    // 3. Group by reading, dropping exact duplicates (keep cheapest).
    let mut keys: Vec<(usize, usize)> = Vec::new(); // row ranges per reading
    let mut kept: Vec<Row> = Vec::with_capacity(rows.len());
    let mut seen = HashSet::new();
    for row in rows {
        if kept.last().map_or(true, |l: &Row| l.key != row.key) {
            if let Some(last) = keys.last_mut() {
                last.1 = kept.len();
            }
            keys.push((kept.len(), 0));
            seen.clear();
        }
        if seen.insert((row.surface.clone(), row.lid, row.rid)) {
            kept.push(row);
        }
    }
    if let Some(last) = keys.last_mut() {
        last.1 = kept.len();
    }
    let rows = kept;

    // 4. BFS trie: node ids are assigned in processing order, so children of
    //    a node are contiguous and entry ranges are monotonic.
    let mut first_child = vec![0u32];
    let mut n_child = vec![0u16];
    let mut label = vec![0u16];
    let mut entry_start: Vec<u32> = Vec::new();
    let mut entries: Vec<Entry> = Vec::with_capacity(rows.len());
    let mut surfaces: Vec<u8> = Vec::new();
    let mut surf_pool: HashMap<&str, (u32, u32)> = HashMap::new();
    let key_of = |k: usize| &rows[keys[k].0].key;

    let mut q = VecDeque::new();
    q.push_back((0usize, 0usize, keys.len(), 0usize));
    while let Some((id, lo, hi, d)) = q.pop_front() {
        debug_assert_eq!(id, entry_start.len());
        entry_start.push(entries.len() as u32);
        let mut k = lo;
        if k < hi && key_of(k).len() == d {
            let (a, b) = keys[k];
            for row in &rows[a..b] {
                let next_sid = surf_pool.len() as u32;
                let (off, sid) = *surf_pool.entry(row.surface.as_str()).or_insert_with(|| {
                    let o = surfaces.len() as u32;
                    surfaces.extend_from_slice(row.surface.as_bytes());
                    (o, next_sid)
                });
                entries.push(Entry {
                    lid: row.lid,
                    rid: row.rid,
                    cost: row.cost,
                    surf_len: row.surface.len() as u16,
                    surf_off: off,
                    sid,
                });
            }
            k += 1;
        }
        let first = label.len() as u32;
        let mut cnt = 0u16;
        while k < hi {
            let c = key_of(k)[d];
            let mut j = k;
            while j < hi && key_of(j)[d] == c {
                j += 1;
            }
            let cid = label.len();
            label.push(c);
            first_child.push(0);
            n_child.push(0);
            q.push_back((cid, k, j, d + 1));
            cnt += 1;
            k = j;
        }
        first_child[id] = first;
        n_child[id] = cnt;
    }
    entry_start.push(entries.len() as u32);

    // 5. Connection matrix: first line N, then N*N costs, row = left rid.
    let ctext = fs::read_to_string(raw.join("connection_single_column.txt"))?;
    let mut lines = ctext.lines();
    let conn_n: usize = lines
        .next()
        .and_then(|l| l.trim().parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad connection header"))?;
    let conn: Vec<i16> = lines
        .take(conn_n * conn_n)
        .map(|l| l.trim().parse::<i32>().unwrap_or(0).clamp(-32768, 32767) as i16)
        .collect();
    if conn.len() != conn_n * conn_n {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "short connection matrix"));
    }

    // 6. English words by frequency rank. Extra words (tech vocabulary) are
    //    inserted at a fixed mid rank when missing.
    //    One-letter words are dropped except "a" and "i". Words in the
    //    blocklist (glued web typos such as "inthe") are dropped.
    let mut en_words: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    if let Some(p) = english_block {
        if let Ok(t) = fs::read_to_string(p) {
            for line in t.lines() {
                let w = line.trim().to_ascii_lowercase();
                if !w.is_empty() && !w.starts_with('#') {
                    seen.insert(w);
                }
            }
        }
    }
    let en_text = fs::read_to_string(raw.join("en_50k.txt"))?;
    for line in en_text.lines() {
        let w = line.split_whitespace().next().unwrap_or("");
        let len_ok = w.len() >= 2 || w == "a" || w == "i";
        if len_ok && w.bytes().all(|b| b.is_ascii_lowercase()) && seen.insert(w.to_string()) {
            en_words.push(w.to_string());
        }
    }
    if let Some(p) = english_extra {
        if let Ok(t) = fs::read_to_string(p) {
            let mut extra = Vec::new();
            for line in t.lines() {
                let w = line.trim().to_ascii_lowercase();
                if w.is_empty() || w.starts_with('#') {
                    continue;
                }
                if seen.insert(w.clone()) {
                    extra.push(w);
                }
            }
            let at = en_words.len().min(3000);
            en_words.splice(at..at, extra);
        }
    }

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
