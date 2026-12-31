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

/// How many words the English list keeps.
const EN_WORDS: usize = 50_000;
/// Workplace words rank at least this high (see `build`).
const EN_EXTRA_RANK: usize = 3000;

/// The English word list with counts, most frequent first, from plain sentences
/// (Tatoeba format or one per line). Contractions count as their parts, and
/// names, which are all over example sentences, count for less.
pub fn english_words(sentences: &str) -> Vec<(String, u32)> {
    #[derive(Default)]
    struct Count {
        all: u32,
        inside: u32,
        capital: u32,
    }
    let mut counts: HashMap<String, Count> = HashMap::new();
    for line in sentences.lines() {
        for (i, raw) in line.rsplit('\t').next().unwrap_or("").split_whitespace().enumerate() {
            let word = raw.trim_matches(|c: char| !c.is_ascii_alphabetic());
            let parts: Vec<&str> = word.split(['\'', '\u{2019}']).collect();
            let whole = parts.len() == 1;
            for part in parts {
                if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphabetic()) {
                    continue;
                }
                let count = counts.entry(part.to_ascii_lowercase()).or_default();
                count.all += 1;
                if whole && i > 0 {
                    count.inside += 1;
                    count.capital += u32::from(part.as_bytes()[0].is_ascii_uppercase());
                }
            }
        }
    }
    let mut words: Vec<(String, u32)> = counts
        .into_iter()
        .filter(|(w, c)| c.all >= 2 && (w.len() >= 2 || w == "a" || w == "i"))
        .map(|(w, c)| {
            let name = w != "i" && c.inside >= 3 && c.capital * 10 > c.inside * 9;
            (w, if name { (c.all / 20).max(1) } else { c.all })
        })
        .collect();
    words.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    words.truncate(EN_WORDS);
    words
}

/// The words of a list file, without comments and counts.
fn list_words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_ascii_lowercase)
}

/// `raw`: Mozc's files. `english`: the list from `english_words`.
pub fn build(raw: &Path, english: &Path, english_extra: Option<&Path>, english_block: Option<&Path>) -> io::Result<Dict> {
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

    // 6. English words by frequency rank. Extra words (tech vocabulary) get a
    //    fixed mid rank when they are missing or rarer: "demo" is rare in example
    //    sentences.
    //    One-letter words are dropped except "a" and "i". Words in the
    //    blocklist (glued web typos such as "inthe") are dropped.
    let mut en_words: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    if let Some(p) = english_block {
        seen.extend(list_words(&fs::read_to_string(p)?));
    }
    let extra: Vec<String> = match english_extra {
        Some(p) => list_words(&fs::read_to_string(p)?).collect(),
        None => Vec::new(),
    };
    for w in list_words(&fs::read_to_string(english)?) {
        let rare = en_words.len() >= EN_EXTRA_RANK && extra.contains(&w);
        if !rare && seen.insert(w.clone()) {
            en_words.push(w);
        }
    }
    let at = en_words.len().min(EN_EXTRA_RANK);
    let extra: Vec<String> = extra.into_iter().filter(|w| seen.insert(w.clone())).collect();
    en_words.splice(at..at, extra);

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
