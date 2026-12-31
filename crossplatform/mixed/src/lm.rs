//! Word-pair (bigram) model trained on plain Japanese text.
//!
//! Training: each corpus sentence (kanji/kana text) is segmented with the same
//! dictionary and Mozc costs, matching on surfaces instead of readings, the
//! way MeCab-style analysers do. We count how often each word appears and how
//! often each pair of words is adjacent.
//!
//! Scoring uses pointwise mutual information: how much more (or less) often a
//! pair occurs than chance predicts from the two words' own frequencies.
//!   delta = -k * clamp(ln((c12 + 0.5) / (E12 + 0.5)), lo, hi),  E12 = c1*c2/N
//! Pairs that go together (昨日 + の) get cheaper. Pairs of common words that
//! never occur together (は + 知ら after 全部) get more expensive. Because
//! independent pairs score about 0, splitting into more words is not rewarded
//! by itself.

use crate::dict::Dict;
use crate::pack;
use std::collections::HashMap;
use std::fs;
use std::hash::{BuildHasherDefault, Hasher};
use std::io;
use std::path::Path;

const MAGIC: &[u8; 8] = b"JPKLM002";
const MAGIC3: &[u8; 8] = b"JPKLM003";
pub const NO_SID: u32 = u32::MAX;

/// Small fast hasher for u64 keys (FxHash constant).
#[derive(Default, Clone, Copy)]
pub struct Fx(u64);
impl Hasher for Fx {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        // splitmix64: full avalanche. A plain multiply only mixes bits upward,
        // so keys sharing their low half (any pair ending in the same word)
        // would collide in the hash table.
        let mut z = (self.0 ^ i).wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        self.0 = z ^ (z >> 31);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}
pub type FxBuild = BuildHasherDefault<Fx>;

pub struct Lm {
    /// Counts per surface id, followed by two class ids (see `class_sahen`).
    pub uni: Vec<u32>,
    pub total: u64,
    pub bi: HashMap<u64, u32, FxBuild>,
    /// Pairs one word apart (w[i-2], w[i]) for a little wider context.
    pub skip: HashMap<u64, u32, FxBuild>,
    pub sentences: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct LmParams {
    pub k: f32,
    /// Weight of the one-word-gap pairs.
    pub k_skip: f32,
    pub lo: f32,
    pub hi: f32,
    /// Both words need at least this many corpus occurrences.
    pub min_count: u32,
}

impl Default for LmParams {
    fn default() -> Self {
        LmParams { k: 350.0, k_skip: 200.0, lo: -3.0, hi: 4.0, min_count: 3 }
    }
}

#[inline]
fn key(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

// Class tokens let English words borrow statistics from Japanese nouns:
// an English word typed as a サ変 noun behaves like 勉強 / 会議 (+する),
// a plain noun like any 名詞,一般.
const POS_SAHEN: u16 = 1841;
const POS_NOUN: u16 = 1851;

impl Lm {
    #[inline]
    pub fn class_sahen(&self) -> u32 {
        (self.uni.len() - 2) as u32
    }

    #[inline]
    pub fn class_noun(&self) -> u32 {
        (self.uni.len() - 1) as u32
    }

    #[inline]
    pub fn known(&self, sid: u32, p: &LmParams) -> bool {
        (sid as usize) < self.uni.len() && self.uni[sid as usize] >= p.min_count
    }

    #[inline]
    fn pmi_cost(&self, map: &HashMap<u64, u32, FxBuild>, a: u32, b: u32, k: f32, p: &LmParams) -> i32 {
        if !self.known(a, p) || !self.known(b, p) {
            return 0;
        }
        let c1 = self.uni[a as usize] as f32;
        let c2 = self.uni[b as usize] as f32;
        let c12 = *map.get(&key(a, b)).unwrap_or(&0) as f32;
        let e = c1 * c2 / self.total.max(1) as f32;
        let score = ((c12 + 0.5) / (e + 0.5)).ln().clamp(p.lo, p.hi);
        -(k * score) as i32
    }

    /// Cost adjustment for word `b` directly after word `a`.
    #[inline]
    pub fn delta(&self, a: u32, b: u32, p: &LmParams) -> i32 {
        self.pmi_cost(&self.bi, a, b, p.k, p)
    }

    /// Cost adjustment for word `c` two positions after word `a`.
    #[inline]
    pub fn delta_skip(&self, a: u32, c: u32, p: &LmParams) -> i32 {
        if p.k_skip == 0.0 {
            return 0;
        }
        self.pmi_cost(&self.skip, a, c, p.k_skip, p)
    }

    /// Train on `corpus`. Every `holdout_every`-th sentence is left out of
    /// the counts; if `holdout` is given, the usable ones are written there as
    /// `kana input \t original sentence` for honest evaluation.
    pub fn train(dict: &Dict, corpus: &Path, holdout: Option<&Path>, holdout_every: usize) -> io::Result<Lm> {
        let text = fs::read_to_string(corpus)?;
        let seg = SurfaceSegmenter::new(dict);
        let n = dict.n_surfaces as usize;
        let (c_sahen, c_noun) = (n as u32, n as u32 + 1);
        let mut uni = vec![0u32; n + 2];
        let mut bi: HashMap<u64, u32, FxBuild> = HashMap::default();
        let mut skip: HashMap<u64, u32, FxBuild> = HashMap::default();
        let (mut total, mut sentences) = (0u64, 0u64);
        let mut toks = Vec::new();
        let class_of = |lid: u16| match lid {
            POS_SAHEN => Some(c_sahen),
            POS_NOUN => Some(c_noun),
            _ => None,
        };
        let mut held = String::new();
        for (li, line) in text.lines().enumerate() {
            // Tatoeba: id \t lang \t sentence. Plain text lines also work.
            let sent = line.rsplit('\t').next().unwrap_or("");
            if sent.is_empty() {
                continue;
            }
            seg.segment(sent, &mut toks);
            if holdout_every > 0 && li % holdout_every == 0 {
                if let Some(input) = holdout_input(dict, sent, &toks) {
                    held.push_str(&input);
                    held.push('\t');
                    held.push_str(sent);
                    held.push('\n');
                }
                continue;
            }
            sentences += 1;
            for (i, &(s, lid, ..)) in toks.iter().enumerate() {
                if s == NO_SID {
                    continue;
                }
                uni[s as usize] += 1;
                total += 1;
                let cls = class_of(lid);
                if let Some(c) = cls {
                    uni[c as usize] += 1;
                }
                if i >= 1 {
                    let (p, plid, ..) = toks[i - 1];
                    if p != NO_SID {
                        *bi.entry(key(p, s)).or_insert(0) += 1;
                        if let Some(c) = cls {
                            *bi.entry(key(p, c)).or_insert(0) += 1;
                        }
                        if let Some(pc) = class_of(plid) {
                            *bi.entry(key(pc, s)).or_insert(0) += 1;
                        }
                    }
                }
                if i >= 2 {
                    let (pp, pplid, ..) = toks[i - 2];
                    if pp != NO_SID {
                        *skip.entry(key(pp, s)).or_insert(0) += 1;
                        if let Some(c) = cls {
                            *skip.entry(key(pp, c)).or_insert(0) += 1;
                        }
                        if let Some(pc) = class_of(pplid) {
                            *skip.entry(key(pc, s)).or_insert(0) += 1;
                        }
                    }
                }
            }
        }
        if let Some(p) = holdout {
            fs::write(p, held)?;
        }
        Ok(Lm { uni, total, bi, skip, sentences })
    }

    /// English word-pair model: adjacent pairs of words from the English
    /// list, counted in plain English sentences (Tatoeba format or one
    /// sentence per line). Word ids are English-list ranks, so the model must
    /// be retrained after `jpk build` changes the list. Punctuation, numbers
    /// and unknown words break a pair. Pairs seen fewer than `min_pair` times
    /// are dropped to keep the file small.
    pub fn train_english(dict: &Dict, corpus: &Path, min_pair: u32) -> io::Result<Lm> {
        let text = fs::read_to_string(corpus)?;
        let n = dict.en_words.len();
        let mut uni = vec![0u32; n + 2];
        let mut bi: HashMap<u64, u32, FxBuild> = HashMap::default();
        let (mut total, mut sentences) = (0u64, 0u64);
        let mut word = String::new();
        for line in text.lines() {
            let sent = line.rsplit('\t').next().unwrap_or("");
            if sent.is_empty() {
                continue;
            }
            sentences += 1;
            let mut prev = NO_SID;
            for raw in sent.split_whitespace() {
                let core = raw.trim_matches(|c: char| !c.is_ascii_alphabetic());
                let ends_clause = raw.ends_with(|c: char| matches!(c, '.' | ',' | '!' | '?' | ';' | ':' | ')' | '"'));
                let starts_clause = raw.starts_with(|c: char| matches!(c, '(' | '"'));
                word.clear();
                let id = if !core.is_empty() && core.bytes().all(|b| b.is_ascii_alphabetic()) {
                    word.extend(core.chars().map(|c| c.to_ascii_lowercase()));
                    dict.english.get(word.as_str()).copied().unwrap_or(NO_SID)
                } else {
                    NO_SID
                };
                if starts_clause {
                    prev = NO_SID;
                }
                if id != NO_SID {
                    uni[id as usize] += 1;
                    total += 1;
                    if prev != NO_SID {
                        *bi.entry(key(prev, id)).or_insert(0) += 1;
                    }
                }
                prev = if ends_clause { NO_SID } else { id };
            }
        }
        bi.retain(|_, c| *c >= min_pair);
        Ok(Lm { uni, total, bi, skip: HashMap::default(), sentences })
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        fs::write(path, self.encode())
    }

    /// Compact format (JPKLM003): word counts as varints, then each pair map
    /// sorted by key with the gap from the previous key and the count as
    /// varints. Keys are (first word << 32 | second word), so pairs that
    /// share a first word sit next to each other and their gaps are small.
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(8 << 20);
        o.extend_from_slice(MAGIC3);
        pack::put(&mut o, self.uni.len() as u64);
        for &u in &self.uni {
            pack::put(&mut o, u as u64);
        }
        o.extend_from_slice(&self.total.to_le_bytes());
        o.extend_from_slice(&self.sentences.to_le_bytes());
        for map in [&self.bi, &self.skip] {
            let mut pairs: Vec<(u64, u32)> = map.iter().map(|(&k, &v)| (k, v)).collect();
            pairs.sort_unstable();
            pack::put(&mut o, pairs.len() as u64);
            let mut prev = 0u64;
            for (k, v) in pairs {
                pack::put(&mut o, k - prev);
                pack::put(&mut o, v as u64);
                prev = k;
            }
        }
        o
    }

    fn decode(b: &[u8]) -> io::Result<Lm> {
        let mut r = pack::Rd::new(b, 8);
        let n = r.get()? as usize;
        let mut uni = Vec::with_capacity(n);
        for _ in 0..n {
            uni.push(r.get()? as u32);
        }
        let total = r.u64_raw()?;
        let sentences = r.u64_raw()?;
        let mut maps = Vec::new();
        for _ in 0..2 {
            let m = r.get()? as usize;
            let mut map: HashMap<u64, u32, FxBuild> = HashMap::with_capacity_and_hasher(m, FxBuild::default());
            let mut k = 0u64;
            for _ in 0..m {
                k += r.get()?;
                map.insert(k, r.get()? as u32);
            }
            maps.push(map);
        }
        let skip = maps.pop().unwrap();
        let bi = maps.pop().unwrap();
        Ok(Lm { uni, total, bi, skip, sentences })
    }

    pub fn load(path: &Path) -> io::Result<Lm> {
        Lm::load_bytes(&fs::read(path)?)
    }

    /// Reads either format: compact JPKLM003, or the older fixed-width JPKLM002.
    pub fn load_bytes(b: &[u8]) -> io::Result<Lm> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "bad or outdated language model file (run `jpk train`)");
        if b.len() >= 8 && &b[..8] == MAGIC3 {
            return Lm::decode(b).map_err(|_| bad());
        }
        if b.len() < 12 || &b[..8] != MAGIC {
            return Err(bad());
        }
        let mut p = 8;
        let u32_at = |b: &[u8], p: &mut usize| -> io::Result<u32> {
            let v = b.get(*p..*p + 4).ok_or_else(bad)?;
            *p += 4;
            Ok(u32::from_le_bytes(v.try_into().unwrap()))
        };
        let n = u32_at(&b, &mut p)? as usize;
        let mut uni = Vec::with_capacity(n);
        for _ in 0..n {
            uni.push(u32_at(&b, &mut p)?);
        }
        let u64_at = |b: &[u8], p: &mut usize| -> io::Result<u64> {
            let v = b.get(*p..*p + 8).ok_or_else(bad)?;
            *p += 8;
            Ok(u64::from_le_bytes(v.try_into().unwrap()))
        };
        let total = u64_at(&b, &mut p)?;
        let sentences = u64_at(&b, &mut p)?;
        let mut maps = Vec::new();
        for _ in 0..2 {
            let m = u32_at(&b, &mut p)? as usize;
            let mut map: HashMap<u64, u32, FxBuild> = HashMap::with_capacity_and_hasher(m, FxBuild::default());
            for _ in 0..m {
                let k = u64_at(&b, &mut p)?;
                let v = u32_at(&b, &mut p)?;
                map.insert(k, v);
            }
            maps.push(map);
        }
        let skip = maps.pop().unwrap();
        let bi = maps.pop().unwrap();
        Ok(Lm { uni, total, bi, skip, sentences })
    }
}

/// (surface id, POS, entry index or u32::MAX, start char, end char)
type Tok = (u32, u16, u32, usize, usize);

/// Kana input for a corpus sentence, built from the readings of its
/// segmentation. Only sentences made of kana, kanji and 。、？！ are used,
/// since other characters cannot be typed back the same way.
fn holdout_input(dict: &Dict, sent: &str, toks: &[Tok]) -> Option<String> {
    let chars: Vec<char> = sent.chars().collect();
    if chars.len() > 40 {
        return None;
    }
    let ok = |c: char| {
        crate::romaji::is_hiragana(c)
            || crate::romaji::is_katakana(c)
            || ('\u{4E00}'..='\u{9FFF}').contains(&c)
            || matches!(c, '々' | 'ー' | '。' | '、' | '？' | '！')
    };
    if !chars.iter().all(|&c| ok(c)) {
        return None;
    }
    let mut out = String::new();
    for &(_, _, ei, s, e) in toks {
        if ei != u32::MAX {
            let node = dict.entry_start.partition_point(|&x| x <= ei) - 1;
            out.push_str(&dict.reading(node as u32));
        } else {
            for &c in &chars[s..e] {
                match c {
                    '。' => out.push('.'),
                    '、' => out.push(','),
                    '？' => out.push('?'),
                    '！' => out.push('!'),
                    c if crate::romaji::is_hiragana(c) || c == 'ー' => out.push(c),
                    c if crate::romaji::is_katakana(c) => out.push(crate::romaji::kata_to_hira(c)),
                    _ => return None,
                }
            }
        }
    }
    Some(out)
}

/// Segments surface text (kanji/kana) into dictionary words with Viterbi.
struct SurfaceSegmenter<'a> {
    dict: &'a Dict,
    by_surface: HashMap<&'a str, Vec<u32>>,
    max_len: usize,
}

const SEG_MAX_PER_SURFACE: usize = 12;
const SEG_UNKNOWN: i32 = 10000;
const SEG_MAX_LEN: usize = 12;

impl<'a> SurfaceSegmenter<'a> {
    fn new(dict: &'a Dict) -> Self {
        let mut by_surface: HashMap<&'a str, Vec<u32>> = HashMap::new();
        for (i, e) in dict.entries.iter().enumerate() {
            by_surface.entry(dict.surface(e)).or_default().push(i as u32);
        }
        let mut max_len = 1;
        for (s, v) in by_surface.iter_mut() {
            v.sort_by_key(|&i| dict.entries[i as usize].cost);
            v.dedup_by_key(|i| (dict.entries[*i as usize].lid, dict.entries[*i as usize].rid));
            v.truncate(SEG_MAX_PER_SURFACE);
            max_len = max_len.max(s.chars().count().min(SEG_MAX_LEN));
        }
        SurfaceSegmenter { dict, by_surface, max_len }
    }

    /// Writes (surface id, POS) of each segment (NO_SID for unknown chars).
    fn segment(&self, sent: &str, out: &mut Vec<Tok>) {
        out.clear();
        let offs: Vec<usize> = sent.char_indices().map(|(i, _)| i).chain(std::iter::once(sent.len())).collect();
        let n = offs.len() - 1;
        // node: (start, end, lid, rid, cost, sid)
        let mut nodes: Vec<(usize, usize, u16, u16, i32, u32, u32)> = Vec::new();
        let mut starts: Vec<Vec<u32>> = vec![Vec::new(); n];
        for s in 0..n {
            for e in s + 1..=(s + self.max_len).min(n) {
                if let Some(ids) = self.by_surface.get(&sent[offs[s]..offs[e]]) {
                    for &i in ids {
                        let en = &self.dict.entries[i as usize];
                        starts[s].push(nodes.len() as u32);
                        nodes.push((s, e, en.lid, en.rid, en.cost as i32, en.sid, i));
                    }
                }
            }
            starts[s].push(nodes.len() as u32);
            nodes.push((s, s + 1, 1851, 1851, SEG_UNKNOWN, NO_SID, u32::MAX));
        }
        let mut ends: Vec<Vec<u32>> = vec![Vec::new(); n + 1];
        for (i, nd) in nodes.iter().enumerate() {
            ends[nd.1].push(i as u32);
        }
        const INF: i32 = i32::MAX / 4;
        let mut best = vec![INF; nodes.len()];
        let mut back = vec![u32::MAX; nodes.len()];
        for s in 0..n {
            for &ni in &starts[s] {
                let nd = nodes[ni as usize];
                let (mut bc, mut bp) = (INF, u32::MAX);
                if s == 0 {
                    bc = self.dict.conn(0, nd.2);
                } else {
                    for &pn in &ends[s] {
                        let b = best[pn as usize];
                        if b >= INF {
                            continue;
                        }
                        let v = b + self.dict.conn(nodes[pn as usize].3, nd.2);
                        if v < bc {
                            bc = v;
                            bp = pn;
                        }
                    }
                }
                if bc < INF {
                    best[ni as usize] = bc + nd.4;
                    back[ni as usize] = bp;
                }
            }
        }
        let mut last = u32::MAX;
        let mut tot = INF;
        for &ni in &ends[n] {
            let b = best[ni as usize];
            if b < INF && b + self.dict.conn(nodes[ni as usize].3, 0) < tot {
                tot = b + self.dict.conn(nodes[ni as usize].3, 0);
                last = ni;
            }
        }
        let mut cur = last;
        while cur != u32::MAX {
            let nd = nodes[cur as usize];
            out.push((nd.5, nd.2, nd.6, nd.0, nd.1));
            cur = back[cur as usize];
        }
        out.reverse();
    }
}
