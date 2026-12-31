//! Lattice + Viterbi conversion over a mixed romaji/English input stream.

use crate::dict::Dict;
use crate::romaji::{hira_to_kata, Kana, Romaji};
use crate::lm::{Lm, LmParams};
use crate::user::UserDict;

mod en;
mod ja;
mod vi;
mod word;

pub use en::{EnParams, English};
pub use vi::{ViParams, Vietnamese};
pub use word::WordLang;

// POS ids from Mozc's id.def (dictionary_oss).
pub const POS_BOS: u16 = 0;
pub const POS_SAHEN: u16 = 1841; // 名詞,サ変接続 (meeting+する)
pub const POS_NOUN: u16 = 1851; // 名詞,一般
pub const POS_PROPER: u16 = 1920; // 名詞,固有名詞,一般
pub const POS_NUM: u16 = 2043; // 名詞,数
pub const POS_SYM: u16 = 2644; // 記号,一般
pub const POS_KUTEN: u16 = 2652; // 記号,句点,。
pub const POS_TOUTEN: u16 = 2658; // 記号,読点,、

/// English words ranked below this are common enough to expect while typing.
const COMMON_RANK: u32 = 10_000;

/// 助詞 and the like: written right against the word before and after it.
fn is_particle(pos: u16) -> bool {
    matches!(pos, 268..=433)
}

/// 助動詞, 動詞, 形容詞, 感動詞: a predicate, so Japanese grammar and not just a term.
fn is_predicate(pos: u16) -> bool {
    matches!(pos, 29..=267 | 434..=1840 | 2196..=2592)
}

/// Goes with the noun after it: 動詞, 形容詞, 接頭詞, 連体詞.
fn is_modifier(pos: u16) -> bool {
    matches!(pos, 434..=1840 | 2196..=2590 | 2596..=2642 | 2659..=2671)
}

/// Candidate short English words (filtered to those that read as romaji).
/// Longest input converted in one call. The search allocates memory that
/// grows with the square of the input length, and node positions are u16.
/// Characters past the limit are kept as typed, unconverted. Input methods
/// commit long before this; callers should send at most this much.
pub const MAX_INPUT_CHARS: usize = 1000;
pub const DEFAULT_SHORT_EN: &str ="a i an in on no to be so me we he do go oh am";

/// Tuning parameters: shared ones here, each language's in its own group.
#[derive(Clone, Debug)]
pub struct Params {
    /// Cost of keeping one typed character as is, when nothing else fits.
    pub char_fallback: i32,
    /// Cost of a run of digits.
    pub number: i32,
    /// Learning: bonus added per pick, extra margin after the pick wins,
    /// ceiling, context bonus, and base cost for words not in the lattice.
    pub learn_step: i32,
    pub learn_margin: i32,
    pub learn_max: i32,
    pub learn_ctx_bonus: i32,
    pub learn_new_base: i32,
    /// Japanese-side parameters (romaji words, kana fallback, Japanese rules).
    pub ja: JaParams,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            char_fallback: 20000,
            number: 1000,
            learn_step: 1000,
            learn_margin: 500,
            learn_max: 20000,
            learn_ctx_bonus: 2500,
            learn_new_base: 4000,
            ja: JaParams::default(),
        }
    }
}

/// Japanese tuning parameters.
#[derive(Clone, Debug)]
pub struct JaParams {
    /// Penalty on a Japanese reading that consumes uppercase letters.
    pub upper_penalty: i32,
    /// Hiragana fallback per romaji step when no dictionary word fits.
    pub kana_fallback: i32,
    /// Penalty for a word ending in っ/ッ directly followed by a word starting
    /// with さ/し/す/せ/そ (ぶっ+して, パリッ+して). That never happens in real
    /// Japanese; it appears when "ss" after an English word (bus+shite) is read
    /// as a double consonant. Words whose っ is only in the reading (発して,
    /// 決して) are unaffected.
    pub sokuon_penalty: i32,
    /// Max entries taken from one reading (entries are sorted by cost).
    pub max_per_reading: usize,
}

impl Default for JaParams {
    fn default() -> Self {
        JaParams {
            upper_penalty: 6000,
            kana_fallback: 9000,
            sokuon_penalty: 3000,
            max_per_reading: 48,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ja,
    En,
    /// Vietnamese syllable (the VN + JP pair).
    Vi,
    /// Korean. Only in what the user taught the EN + KO pair, which has its own
    /// engine (`ko`).
    Ko,
    Num,
    Sym,
    Kana,
    Lit,
}

impl Kind {
    /// English or Vietnamese: a word of the space-separated language next
    /// to Japanese.
    pub fn is_word_lang(self) -> bool {
        matches!(self, Kind::En | Kind::Vi)
    }
}

#[derive(Clone, Debug)]
enum Out {
    /// Dictionary entry index + trie node (for the reading).
    Entry(u32, u32),
    /// The input chars themselves (English, numbers, literals).
    Span,
    Kana(&'static str),
    KanaChar(char),
    Str(&'static str),
    /// Learned user entry id, and its word id in the word-pair model.
    User(u32, u32),
    /// A Vietnamese syllable: the text is decoded again from the typed keys.
    Vi,
}

#[derive(Clone, Debug)]
struct Node {
    s: u16,
    e: u16,
    lid: u16,
    rid: u16,
    cost: i32,
    kind: Kind,
    out: Out,
}

/// Per-input facts the language modules read while adding lattice nodes.
/// Positions count the input with spaces removed.
pub(super) struct Scan<'a> {
    pub chars: &'a [char],
    /// upper[i] = number of uppercase letters before position i.
    pub upper: &'a [u16],
    /// reach[s * w + e]: span [s, e) reads fully as romaji.
    pub reach: &'a [bool],
    /// sp[i]: a space was typed before position i (see `space_marks`).
    pub sp: &'a [bool],
    pub w: usize,
}

/// Buffers reused across positions while building the lattice.
#[derive(Default)]
pub(super) struct Scratch {
    pub stack: Vec<(usize, u32)>,
    pub visited: Vec<(usize, u32)>,
    pub steps: Vec<(usize, Kana)>,
    pub lower: String,
}

#[derive(Clone, Debug)]
pub struct Segment {
    /// Positions in the input with spaces removed.
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub reading: String,
    pub kind: Kind,
    /// Lowercased typed text of this segment (the learning key).
    pub key: String,
    /// How much more expensive the best sentence that does NOT use this
    /// segment is. Bigger = more certain. `i32::MAX` when nothing competes.
    pub margin: i32,
    /// margin >= the engine's confidence threshold: safe to auto-apply.
    pub confident: bool,
    /// The strongest competitor's text over (part of) this span, if any.
    pub runner_up: Option<String>,
    /// Input span the competitor covers (may cover several segments).
    pub runner_up_span: Option<(usize, usize)>,
    pub learned: bool,
    pub candidates: Vec<String>,
    /// The same typed span in the other language: English (as typed, split
    /// into known words) for a Japanese segment, the best Japanese reading
    /// for an English one. Filled only when candidates are requested.
    pub flip: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Conversion {
    pub text: String,
    pub segments: Vec<Segment>,
    pub lattice_nodes: usize,
    pub cost: i32,
    /// Whole-sentence alternatives, best first, each with its extra cost
    /// over the best sentence (approximate: word-pair costs are counted only
    /// before the changed word). The first entry is `text` with 0. Empty
    /// unless asked for with `convert_nbest`.
    pub alternatives: Vec<(String, i32)>,
}

pub struct Engine {
    pub dict: Dict,
    pub params: Params,
    pub user: UserDict,
    pub lm: Option<Lm>,
    pub lm_params: LmParams,
    /// How many best predecessors are re-scored with word-pair costs.
    pub lm_beam: usize,
    /// Segments with a margin below this are shown to the user as unsure.
    pub confidence_threshold: i32,
    /// Skip word-pair scoring for a word whose cost is already this much
    /// above the best word ending at the same position (beam pruning).
    pub lm_prune: i32,
    /// English words borrow Japanese noun statistics in the word-pair model.
    pub lm_en_class: bool,
    /// Which language is the word language next to Japanese. The core
    /// reaches it only through the hooks in `word.rs`.
    pub word_lang: WordLang,
    /// English (the word language of the EN + JA pair).
    pub en: English,
    /// The common English words in order, to look up beginnings of words.
    common_words: Vec<Box<str>>,
    /// Vietnamese (the word language of the VN + JP pair); empty unless loaded.
    pub vi: Vietnamese,
    /// Per-entry extra cost: corpus-frequency penalty among words that share
    /// a reading, plus a penalty for ASCII surfaces of kana readings.
    entry_pen: Vec<i16>,
    romaji: Romaji,
}

const INF: i32 = i32::MAX / 4;

fn is_kana(text: &str) -> bool {
    text.chars().all(|c| matches!(c, '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30F6}' | 'ー'))
}

/// Cost of a learned spelling that the dictionary lacks, on top of the cost of
/// the word it is another spelling of.
const LEARN_SPELLING: i32 = 500;

/// A learned English or Vietnamese word in lowercase, with the capitals typed
/// this time: a pick of "i" must not turn a later "I" into "i".
fn with_capitals(surface: &str, typed: &[char]) -> String {
    let latin = surface.chars().all(|c| c < '\u{2000}' && !c.is_uppercase());
    if !latin || !typed.first().is_some_and(|c| c.is_ascii_uppercase()) {
        return surface.to_string();
    }
    if typed.len() > 1 && typed.iter().all(|c| !c.is_ascii_lowercase()) {
        return surface.to_uppercase();
    }
    let mut rest = surface.chars();
    rest.next().map_or(String::new(), |c| c.to_uppercase().chain(rest).collect())
}

impl Engine {
    pub fn new(dict: Dict) -> Self {
        let mut e = Engine {
            dict,
            params: Params::default(),
            user: UserDict::new(),
            lm: None,
            lm_params: LmParams::default(),
            lm_beam: 16,
            lm_prune: 3000,
            confidence_threshold: 2000,
            lm_en_class: true,
            word_lang: WordLang::English,
            en: English::default(),
            common_words: Vec::new(),
            vi: Vietnamese::default(),
            entry_pen: Vec::new(),
            romaji: Romaji::new(),
        };
        let words: Vec<&str> = DEFAULT_SHORT_EN.split_whitespace().collect();
        e.set_short_en_words(&words);
        e.common_words = e.dict.english.iter().filter(|&(_, &rank)| rank < COMMON_RANK).map(|(w, _)| (**w).into()).collect();
        e.common_words.sort_unstable();
        e
    }

    /// The written form of a node, without allocating, for the node kinds
    /// that have one (dictionary words, kana fallbacks, learned words).
    fn surface_of<'a>(&'a self, nd: &'a Node) -> Option<&'a str> {
        match &nd.out {
            Out::Entry(ei, _) => Some(self.dict.surface(&self.dict.entries[*ei as usize])),
            Out::Kana(k) => Some(k),
            Out::User(id, _) => Some(self.user.items[*id as usize].surface.as_str()),
            _ => None,
        }
    }

    /// A short English function word node (see `Params::short_en_words`).
    /// `sp[i]`: a space was typed before input position i (`sp[n]`: after
    /// the last character). Positions count the input with spaces removed.
    pub fn space_marks(input: &str) -> Vec<bool> {
        let mut sp = Vec::with_capacity(input.len() + 1);
        let mut pending = false;
        for c in input.chars() {
            if c == ' ' || c == '\u{3000}' {
                pending = true;
                continue;
            }
            sp.push(pending && !sp.is_empty());
            pending = false;
        }
        let trailing = pending && !sp.is_empty();
        sp.push(trailing);
        sp
    }

    pub fn convert(&self, input: &str, with_candidates: bool) -> Conversion {
        self.run(input, with_candidates).0
    }

    /// The same text and segments as `convert`, without what only a choice list
    /// needs: candidates, margins, runners-up. For every key while typing.
    pub fn convert_text(&self, input: &str) -> Conversion {
        self.run_k(input, false, 0, false).0
    }

    /// Like `convert`, plus up to `k` whole-sentence alternatives in
    /// `Conversion::alternatives` (what an input method shows as its
    /// candidate list for the whole input).
    pub fn convert_nbest(&self, input: &str, with_candidates: bool, k: usize) -> Conversion {
        self.run_k(input, with_candidates, k, true).0
    }

    fn run(&self, input: &str, with_candidates: bool) -> (Conversion, Vec<Node>, Vec<char>) {
        self.run_k(input, with_candidates, 0, true)
    }

    fn run_k(&self, input: &str, with_candidates: bool, k: usize, margins: bool) -> (Conversion, Vec<Node>, Vec<char>) {
        let p = &self.params;
        let (input, overflow) = match input.char_indices().nth(MAX_INPUT_CHARS) {
            Some((i, _)) => input.split_at(i),
            None => (input, ""),
        };

        // Spaces are hard segment boundaries, not output.
        let mut chars: Vec<char> = Vec::with_capacity(input.len());
        let mut boundary: Vec<bool> = Vec::with_capacity(input.len() + 1);
        let mut pending = false;
        for c in input.chars() {
            if c == ' ' || c == '\u{3000}' {
                pending = true;
                continue;
            }
            boundary.push(pending && !chars.is_empty());
            chars.push(c);
            pending = false;
        }
        let sp = Self::space_marks(input);
        let n = chars.len();
        if n == 0 {
            return (Conversion { text: overflow.to_string(), segments: vec![], lattice_nodes: 0, cost: 0, alternatives: vec![] }, vec![], chars);
        }
        let mut next_b = vec![n; n + 1];
        {
            let mut nb = n;
            for i in (0..n).rev() {
                next_b[i] = nb;
                if boundary[i] {
                    nb = i;
                }
            }
        }
        let mut upper = vec![0u16; n + 1];
        for i in 0..n {
            upper[i + 1] = upper[i] + chars[i].is_ascii_uppercase() as u16;
        }

        // reach[s*(n+1)+e]: span [s,e) is fully readable as romaji.
        let w = n + 1;
        let mut reach = vec![false; n * w];
        let mut steps = Vec::with_capacity(8);
        for s in (0..n).rev() {
            self.ja_steps(&chars, &sp, s, next_b[s], &mut steps);
            for &(len, _) in &steps {
                let e = s + len;
                reach[s * w + e] = true;
                if e < n {
                    for k in e + 1..=next_b[s] {
                        if reach[e * w + k] {
                            reach[s * w + k] = true;
                        }
                    }
                }
            }
        }

        let mut nodes: Vec<Node> = Vec::with_capacity(n * 64);
        let mut starts: Vec<Vec<u32>> = vec![Vec::new(); n];
        let scan = Scan { chars: &chars, upper: &upper, reach: &reach, sp: &sp, w };
        let mut scratch = Scratch::default();

        for s in 0..n {
            let lim = next_b[s];
            let c0 = chars[s];
            self.ja_nodes(&scan, s, lim, &mut nodes, &mut starts[s], &mut scratch);
            self.word_nodes(&scan, s, lim, &mut nodes, &mut starts[s], &mut scratch.lower);
            if let Some(e) = Self::address_end(&chars, &sp, s, lim) {
                starts[s].push(nodes.len() as u32);
                nodes.push(Node { s: s as u16, e: e as u16, lid: POS_NOUN, rid: POS_NOUN, cost: 0, kind: Kind::Lit, out: Out::Span });
            }
            let mut push = |nodes: &mut Vec<Node>, nd: Node| {
                starts[s].push(nodes.len() as u32);
                nodes.push(nd);
            };

            // 4. Numbers (maximal digit runs).
            if c0.is_ascii_digit() && (s == 0 || !chars[s - 1].is_ascii_digit()) {
                let mut e = s;
                while e < lim && chars[e].is_ascii_digit() {
                    e += 1;
                }
                push(
                    &mut nodes,
                    Node { s: s as u16, e: e as u16, lid: POS_NUM, rid: POS_NUM, cost: p.number, kind: Kind::Num, out: Out::Span },
                );
            }

            // 5. Punctuation.
            if let Some((t, pos)) = Self::ja_symbol(c0) {
                push(
                    &mut nodes,
                    Node { s: s as u16, e: (s + 1) as u16, lid: pos, rid: pos, cost: 0, kind: Kind::Sym, out: Out::Str(t) },
                );
            }

            // 6. Literal fallback keeps the lattice connected.
            push(
                &mut nodes,
                Node {
                    s: s as u16,
                    e: (s + 1) as u16,
                    lid: POS_SYM,
                    rid: POS_SYM,
                    cost: if c0.is_ascii() { p.char_fallback } else { 2000 },
                    kind: Kind::Lit,
                    out: Out::Span,
                },
            );
        }

        // 7. Learned user entries matching any typed span.
        if self.user.max_len > 0 {
            let mut key = String::with_capacity(32);
            for s in 0..n {
                key.clear();
                let lim = next_b[s].min(s + self.user.max_len);
                for e in s + 1..=lim {
                    key.push(chars[e - 1].to_ascii_lowercase());
                    if let Some(ids) = self.user.lookup(&key) {
                        for &id in ids {
                            let it = &self.user.items[id as usize];
                            if it.removed || self.is_raw_telex(&it.key, &it.surface) {
                                continue;
                            }
                            let bonus = self.user.effective_bonus(it);
                            // The pick is for the word in all its roles: 川口
                            // the surname is what さん follows, and with only
                            // the other one learned, さん would become 山.
                            let entries = || {
                                let of_span = |nd: &&Node| nd.e as usize == e && matches!(nd.out, Out::Entry(..));
                                starts[s].iter().map(|&i| &nodes[i as usize]).filter(of_span)
                            };
                            let roles_of = |surface: &str, extra: i32| -> Vec<(u16, u16, i32, u32)> {
                                let same = entries().filter(|nd| self.surface_of(nd) == Some(surface));
                                same.map(|nd| (nd.lid, nd.rid, nd.cost + extra, self.node_sid(nd))).collect()
                            };
                            let mut roles = roles_of(&it.surface, 0);
                            if roles.is_empty() && it.kind == Kind::Ja {
                                // Another spelling (かわぐち) has the roles of the
                                // likeliest word.
                                if let Some(likely) = entries().min_by_key(|nd| nd.cost).and_then(|nd| self.surface_of(nd)) {
                                    roles = roles_of(likely, LEARN_SPELLING);
                                }
                            }
                            if roles.is_empty() {
                                roles.push((it.lid, it.rid, it.base, crate::lm::NO_SID));
                            }
                            for (lid, rid, cost, sid) in roles {
                                starts[s].push(nodes.len() as u32);
                                nodes.push(Node { s: s as u16, e: e as u16, lid, rid, cost: cost - bonus, kind: it.kind, out: Out::User(id, sid) });
                            }
                        }
                    }
                }
            }
        }

        // English word ids for the pair model.
        let word_ids: Vec<(u32, bool)> = if self.word_lm().is_some() {
            let mut buf = String::new();
            nodes.iter().map(|nd| self.word_id(nd, &chars, &mut buf)).collect()
        } else {
            Vec::new()
        };

        // Viterbi. ends[e] lists nodes ending at e.
        let mut ends: Vec<Vec<u32>> = vec![Vec::new(); n + 1];
        for (i, nd) in nodes.iter().enumerate() {
            ends[nd.e as usize].push(i as u32);
        }
        let mut best = vec![INF; nodes.len()];
        let mut back = vec![u32::MAX; nodes.len()];
        // Whether the best path into a node contains an English word.
        let mut seen_word = vec![false; nodes.len()];
        // A Japanese node is "orphaned" when its own best predecessor is the
        // start of input or a non-Japanese node (English, number, symbol).
        // Defined as a macro because `back` and `nodes` are borrowed mutably
        // elsewhere in the loop.
        macro_rules! orphan_of {
            ($back:expr, $nodes:expr, $i:expr) => {{
                let pp = $back[$i as usize];
                pp == u32::MAX || !matches!($nodes[pp as usize].kind, Kind::Ja | Kind::Kana)
            }};
        }
        // Best cost found so far for any node ending at each position.
        let mut end_best = vec![INF; n + 1];
        // Viterbi state = (right POS id, previous-was-English, English-seen).
        // The flags let us reward English chains and mixed-mode sentences
        // without touching Mozc's matrix.
        let cn = self.dict.conn_n;
        let chain = self.word_chain_bonus();
        let word_ctx = self.word_context_bonus();
        let mut lid_cache: Vec<(i32, u32)> = vec![(INF, u32::MAX); cn * 2];
        let mut touched: Vec<usize> = Vec::new();
        let mut prevs: Vec<(u16, bool, bool, i32, u32)> = Vec::new();
        let mut rid_best: Vec<(i32, u32)> = vec![(INF, u32::MAX); cn * 4];
        let mut rid_touched: Vec<usize> = Vec::new();
        let mut topk: Vec<u32> = Vec::new();
        let mut sid_cache: Vec<(u32, u32)> = Vec::new();
        let mut deltas: Vec<i32> = Vec::new();

        for s in 0..n {
            prevs.clear();
            if s == 0 {
                prevs.push((POS_BOS, false, false, 0, u32::MAX));
            } else {
                for &ni in &ends[s] {
                    let b = best[ni as usize];
                    if b >= INF {
                        continue;
                    }
                    let nd = &nodes[ni as usize];
                    let key = nd.rid as usize * 4 + self.is_word(nd.kind) as usize * 2 + seen_word[ni as usize] as usize;
                    let slot = &mut rid_best[key];
                    if slot.0 == INF {
                        rid_touched.push(key);
                    }
                    if b < slot.0 {
                        *slot = (b, ni);
                    }
                }
                for &k in &rid_touched {
                    let (c, ni) = rid_best[k];
                    prevs.push(((k / 4) as u16, (k / 2) % 2 == 1, k % 2 == 1, c, ni));
                    rid_best[k] = (INF, u32::MAX);
                }
                rid_touched.clear();
            }
            if prevs.is_empty() {
                continue;
            }
            topk.clear();
            sid_cache.clear();
            deltas.clear();
            if self.lm.is_some() && s > 0 {
                topk.extend(ends[s].iter().copied().filter(|&pn| best[pn as usize] < INF && self.node_sid(&nodes[pn as usize]) != crate::lm::NO_SID));
                // Predecessors with the same word and right POS give identical
                // pair costs, so keep only the cheapest of each (many overlapping
                // English spans share one class id).
                topk.sort_unstable_by_key(|&pn| best[pn as usize]);
                let k = self.lm_beam;
                let mut kept = 0;
                for i in 0..topk.len() {
                    let pn = topk[i];
                    let nd = &nodes[pn as usize];
                    let (sid, rid) = (self.node_sid(nd), nd.rid);
                    if topk[..kept].iter().any(|&q| q != pn && self.node_sid(&nodes[q as usize]) == sid && nodes[q as usize].rid == rid) {
                        continue;
                    }
                    topk[kept] = pn;
                    kept += 1;
                    if kept == k {
                        break;
                    }
                }
                topk.truncate(kept);
            }
            for &ni in &starts[s] {
                let nd = &nodes[ni as usize];
                let is_word = self.is_word(nd.kind);
                if let Out::User(id, _) = nd.out {
                    let it = &self.user.items[id as usize];
                    if !it.ctx.is_empty() || it.ctx_only {
                        // Context-aware: score each predecessor individually (rare).
                        // A context-only pick exists only after a word it was
                        // picked after ("^" = start of the input).
                        let (mut bc, mut bp) = (INF, u32::MAX);
                        if s == 0 && (!it.ctx_only || it.ctx.iter().any(|(c, _)| c == "^")) {
                            bc = self.dict.conn(POS_BOS, nd.lid);
                        }
                        for &pn in &ends[s] {
                            let b = best[pn as usize];
                            if b >= INF {
                                continue;
                            }
                            let pnd = &nodes[pn as usize];
                            let mut v = b + self.dict.conn(pnd.rid, nd.lid);
                            if is_word && self.is_word(pnd.kind) {
                                v -= chain;
                            }
                            if is_word && seen_word[pn as usize] {
                                v -= word_ctx;
                            }
                            let t = self.node_text(pnd, &chars);
                            if it.ctx.iter().any(|(c, _)| *c == t) {
                                v -= p.learn_ctx_bonus;
                            } else if it.ctx_only {
                                continue;
                            }
                            if v < bc {
                                bc = v;
                                bp = pn;
                            }
                        }
                        best[ni as usize] = if bc >= INF { INF } else { bc.saturating_add(nd.cost) };
                        back[ni as usize] = bp;
                        seen_word[ni as usize] = is_word || (bp != u32::MAX && seen_word[bp as usize]);
                        continue;
                    }
                }
                let key = nd.lid as usize * 2 + is_word as usize;
                if lid_cache[key].0 == INF {
                    let mut bc = INF;
                    let mut bp = u32::MAX;
                    for &(r, pen, pseen, c, pn) in &prevs {
                        let mut v = c + self.dict.conn(r, nd.lid);
                        if is_word && pen {
                            v -= chain;
                        }
                        if is_word && pseen {
                            v -= word_ctx;
                        }
                        if v < bc {
                            bc = v;
                            bp = pn;
                        }
                    }
                    lid_cache[key] = (bc, bp);
                    touched.push(key);
                }
                let (mut bc, mut bp) = lid_cache[key];
                let competitive = bc.saturating_add(nd.cost) <= end_best[nd.e as usize].saturating_add(self.lm_prune);
                if let Some(lm) = &self.lm {
                    let sid = self.node_sid(nd);
                    if s > 0 && competitive && lm.known(sid, &self.lm_params) {
                        // Re-score the best predecessors with word-pair costs.
                        // Deltas depend only on (prev surface, this surface), and a
                        // reading has many POS variants of one surface, so cache
                        // them per surface for this position.
                        let base = match sid_cache.iter().find(|x| x.0 == sid) {
                            Some(x) => x.1 as usize,
                            None => {
                                let i = deltas.len();
                                for &pn in &topk {
                                    deltas.push(self.pair_cost(lm, &nodes, &back, pn, sid));
                                }
                                sid_cache.push((sid, i as u32));
                                i
                            }
                        };
                        let (mut vb, mut pb) = (INF, u32::MAX);
                        for (j, &pn) in topk.iter().enumerate() {
                            let mut v = best[pn as usize] + self.dict.conn(nodes[pn as usize].rid, nd.lid) + deltas[base + j];
                            if is_word && self.is_word(nodes[pn as usize].kind) {
                                v -= chain;
                            }
                            if is_word && seen_word[pn as usize] {
                                v -= word_ctx;
                            }
                            if v < vb {
                                vb = v;
                                pb = pn;
                            }
                        }
                        if bp != u32::MAX && !topk.contains(&bp) {
                            let pnd = &nodes[bp as usize];
                            let mut v = best[bp as usize] + self.dict.conn(pnd.rid, nd.lid) + self.pair_cost(lm, &nodes, &back, bp, sid);
                            if is_word && self.is_word(pnd.kind) {
                                v -= chain;
                            }
                            if is_word && seen_word[bp as usize] {
                                v -= word_ctx;
                            }
                            if v < vb {
                                vb = v;
                                pb = bp;
                            }
                        }
                        if vb < INF {
                            bc = vb;
                            bp = pb;
                        }
                    }
                }
                // English pair model: re-score English predecessors with the
                // pair cost. If the chosen predecessor got more expensive, the
                // others compete again.
                if let (true, Some(elm)) = (is_word && bp != u32::MAX, self.word_lm()) {
                    let me = word_ids[ni as usize];
                    let lm_pair = |pn: u32| match &self.lm {
                        Some(lm) if lm.known(self.node_sid(nd), &self.lm_params) => self.pair_cost(lm, &nodes, &back, pn, self.node_sid(nd)),
                        _ => 0,
                    };
                    let bp_word = self.is_word(nodes[bp as usize].kind);
                    let adj0 = if bp_word { self.word_pair(elm, word_ids[bp as usize], me) } else { 0 };
                    let (mut vb, mut pb) = (bc + adj0, bp);
                    for &pn in &ends[s] {
                        if best[pn as usize] >= INF || pn == bp {
                            continue;
                        }
                        let q = &nodes[pn as usize];
                        let q_word = self.is_word(q.kind);
                        if !q_word && adj0 <= 0 {
                            continue;
                        }
                        let mut v = best[pn as usize] + self.dict.conn(q.rid, nd.lid);
                        if q_word {
                            v += self.word_pair(elm, word_ids[pn as usize], me) - chain;
                        }
                        if seen_word[pn as usize] {
                            v -= word_ctx;
                        }
                        if v >= vb {
                            continue;
                        }
                        v += lm_pair(pn);
                        if v < vb {
                            vb = v;
                            pb = pn;
                        }
                    }
                    bc = vb;
                    bp = pb;
                }
                // English-split check: if the best way into this English word is
                // a Japanese piece that, together with it, spells a known English
                // word, charge the split and let other predecessors compete.
                if is_word && bp != u32::MAX && self.word_split_penalty() > 0 {
                    let pnd = &nodes[bp as usize];
                    if pnd.kind == Kind::Ja && orphan_of!(back, nodes, bp) && self.forms_word(&chars, pnd.s as usize, nd.e as usize) {
                        let (mut vb, mut pb) = (bc + self.word_split_penalty(), bp);
                        for &pn in &ends[s] {
                            if best[pn as usize] >= INF || pn == bp {
                                continue;
                            }
                            let q = &nodes[pn as usize];
                            let split = q.kind == Kind::Ja && orphan_of!(back, nodes, pn) && self.forms_word(&chars, q.s as usize, nd.e as usize);
                            let mut v = best[pn as usize] + self.dict.conn(q.rid, nd.lid);
                            if self.is_word(q.kind) {
                                v -= chain;
                            }
                            if seen_word[pn as usize] {
                                v -= word_ctx;
                            }
                            if split {
                                v += self.word_split_penalty();
                            }
                            if v < vb {
                                vb = v;
                                pb = pn;
                            }
                        }
                        bc = vb;
                        bp = pb;
                    }
                }
                // Sokuon check: a word ending in っ before a さ-row word is junk.
                if !is_word && bp != u32::MAX && p.ja.sokuon_penalty > 0 && self.starts_s_row(nd) && self.ends_sokuon(&nodes[bp as usize]) {
                    let (mut vb, mut pb) = (bc + p.ja.sokuon_penalty, bp);
                    for &pn in &ends[s] {
                        if best[pn as usize] >= INF || pn == bp {
                            continue;
                        }
                        let q = &nodes[pn as usize];
                        let mut v = best[pn as usize] + self.dict.conn(q.rid, nd.lid);
                        if self.ends_sokuon(q) {
                            v += p.ja.sokuon_penalty;
                        }
                        if v < vb {
                            vb = v;
                            pb = pn;
                        }
                    }
                    bc = vb;
                    bp = pb;
                }
                // Short-English check: a short English word (no, to, a) must be
                // followed by English; before anything else it pays the tail
                // penalty and other predecessors compete.
                if !is_word && bp != u32::MAX && self.word_tail_penalty() > 0 && self.is_short_word(&nodes[bp as usize], &chars, &sp) {
                    let (mut vb, mut pb) = (bc + self.word_tail_penalty(), bp);
                    for &pn in &ends[s] {
                        if best[pn as usize] >= INF || pn == bp {
                            continue;
                        }
                        let q = &nodes[pn as usize];
                        let mut v = best[pn as usize] + self.dict.conn(q.rid, nd.lid);
                        if self.is_short_word(q, &chars, &sp) {
                            v += self.word_tail_penalty();
                        }
                        if v < vb {
                            vb = v;
                            pb = pn;
                        }
                    }
                    bc = vb;
                    bp = pb;
                }
                best[ni as usize] = bc + nd.cost;
                back[ni as usize] = bp;
                seen_word[ni as usize] = is_word || (bp != u32::MAX && seen_word[bp as usize]);
                let eb = &mut end_best[nd.e as usize];
                if best[ni as usize] < *eb {
                    *eb = best[ni as usize];
                }
            }
            for &k in &touched {
                lid_cache[k] = (INF, u32::MAX);
            }
            touched.clear();
        }

        let mut last = u32::MAX;
        let mut total = INF;
        for &ni in &ends[n] {
            let b = best[ni as usize];
            if b >= INF {
                continue;
            }
            let mut v = b + self.dict.conn(nodes[ni as usize].rid, POS_BOS);
            if self.is_short_word(&nodes[ni as usize], &chars, &sp) {
                v += self.word_tail_penalty();
            }
            if v < total {
                total = v;
                last = ni;
            }
        }
        let mut path = Vec::new();
        let mut cur = last;
        while cur != u32::MAX {
            path.push(cur);
            cur = back[cur as usize];
        }
        path.reverse();

        let (beta, next) = if margins { self.backward(&nodes, &starts, &ends, &best, n, &chars, &sp) } else { Default::default() };
        let conf = if margins { self.margins(&nodes, &beta, &best, &path, n) } else { vec![(i32::MAX, u32::MAX); path.len()] };

        let mut segments = Vec::with_capacity(path.len());
        let mut text = String::new();
        let mut prev_word = false;
        for (pi, &ni) in path.iter().enumerate() {
            let nd = &nodes[ni as usize];
            let t = self.node_text(nd, &chars);
            let is_word = self.is_word(nd.kind);
            if is_word && prev_word {
                text.push(' ');
            }
            prev_word = is_word;
            text.push_str(&t);
            let reading = match nd.out {
                Out::Entry(_, tn) => self.dict.reading(tn),
                _ => String::new(),
            };
            let mut flip = None;
            let candidates = if with_candidates {
                let prev_rid = if pi == 0 { POS_BOS } else { nodes[path[pi - 1] as usize].rid };
                let prev_sid = if pi == 0 { crate::lm::NO_SID } else { self.node_sid(&nodes[path[pi - 1] as usize]) };
                let next_lid = path.get(pi + 1).map(|&x| nodes[x as usize].lid).unwrap_or(POS_BOS);
                let (fs, fe) = (nd.s as usize, nd.e as usize);
                flip = match nd.kind {
                    Kind::Ja | Kind::Kana => self.word_reading(&chars, fs, fe),
                    // (In the Vietnamese pair English words are Lit: use, name.)
                    k if (self.is_word(k) || k == Kind::Lit && self.word_lang == WordLang::Vietnamese) && chars[fs..fe].iter().all(|c| c.is_ascii_lowercase()) => starts[fs]
                        .iter()
                        .map(|&i| &nodes[i as usize])
                        .filter(|x| x.e == nd.e && x.kind == Kind::Ja && matches!(x.out, Out::Entry(..)))
                        .min_by_key(|x| self.dict.conn(prev_rid, x.lid) + x.cost + self.dict.conn(x.rid, next_lid))
                        .map(|x| self.node_text(x, &chars))
                        .or_else(|| self.vi_other(&chars, fs, fe, &t)),
                    k if self.is_word(k) || k == Kind::Lit => self.vi_other(&chars, fs, fe, &t),
                    _ => None,
                }
                .filter(|f| *f != t);
                self.candidates(&nodes, &starts[nd.s as usize], nd.e, prev_rid, prev_sid, next_lid, &chars, &reading)
            } else {
                Vec::new()
            };
            let key: String = chars[nd.s as usize..nd.e as usize].iter().map(|c| c.to_ascii_lowercase()).collect();
            let learned = matches!(nd.out, Out::User(..));
            let (margin, alt) = conf[pi];
            let runner_up = if alt == u32::MAX { None } else { Some(self.node_text(&nodes[alt as usize], &chars)) };
            let runner_up_span = if alt == u32::MAX { None } else { Some((nodes[alt as usize].s as usize, nodes[alt as usize].e as usize)) };
            segments.push(Segment {
                start: nd.s as usize,
                end: nd.e as usize,
                text: t,
                reading,
                kind: nd.kind,
                key,
                learned,
                margin,
                confident: margin >= self.confidence_threshold,
                runner_up,
                runner_up_span,
                candidates,
                flip,
            });
        }
        let (pieces, rendered) = self.render(&nodes, &path, &chars, &boundary);
        text = rendered;
        // As rendered: punctuation, and a dash that isn't the vowel mark ー.
        for (seg, piece) in segments.iter_mut().zip(pieces) {
            seg.text = piece;
        }
        let mut alternatives = if k > 0 { self.alternatives(&nodes, &best, &back, &beta, &next, &path, &chars, &boundary, k) } else { Vec::new() };
        text.push_str(overflow);
        for a in &mut alternatives {
            a.0.push_str(overflow);
        }
        let conv = Conversion { text, segments, lattice_nodes: nodes.len(), cost: total, alternatives };
        (conv, nodes, chars)
    }

    /// Per-segment confidence by min-marginals: forward cost `best[n]` plus a
    /// backward pass `beta[n]` (cheapest way from n to the end) gives the
    /// cheapest full sentence through any node. A segment's margin is the
    /// cheapest sentence through a node that overlaps the segment but outputs
    /// something different, minus the sentence through the chosen node.
    /// The backward pass uses POS connections and the English chain bonus
    /// but not word-pair costs, so margins are approximate (calibrated with
    /// `jpk calibrate`).
    fn margins(&self, nodes: &[Node], beta: &[i32], best: &[i32], path: &[u32], n: usize) -> Vec<(i32, u32)> {
        // Which path segment covers each input position.
        let mut seg_at = vec![0usize; n];
        for (i, &pn) in path.iter().enumerate() {
            let nd = &nodes[pn as usize];
            for p in nd.s as usize..nd.e as usize {
                seg_at[p] = i;
            }
        }
        let through: Vec<i32> = path.iter().map(|&p| best[p as usize].saturating_add(beta[p as usize])).collect();
        let mut out: Vec<(i32, u32)> = vec![(INF, u32::MAX); path.len()];
        for (ni, nd) in nodes.iter().enumerate() {
            let t = best[ni].saturating_add(beta[ni]);
            if t >= INF {
                continue;
            }
            for si in seg_at[nd.s as usize]..=seg_at[nd.e as usize - 1] {
                if t >= out[si].0 {
                    continue;
                }
                let c = &nodes[path[si] as usize];
                if ni as u32 == path[si] {
                    continue;
                }
                // Same span and same output = same choice (e.g. other POS).
                if nd.s == c.s && nd.e == c.e && self.same_output(nd, c) {
                    continue;
                }
                out[si] = (t, ni as u32);
            }
        }
        out.iter()
            .zip(&through)
            .map(|(&(alt, ni), &th)| if alt >= INF { (i32::MAX, u32::MAX) } else { (alt - th, ni) })
            .collect()
    }

    /// Whole-sentence alternatives. For every node, the cheapest sentence
    /// through it costs about `best + beta`; nodes are visited cheapest
    /// first. Each sentence is the node's best way in (back pointers, with
    /// word-pair costs), the node, then its best way out (`next`) until it
    /// meets a boundary of the best sentence, whose remaining words are kept.
    /// So alternatives change as little as possible, like an input method's
    /// candidate list. Duplicates by text are dropped.
    #[allow(clippy::too_many_arguments)]
    fn alternatives(&self, nodes: &[Node], best: &[i32], back: &[u32], beta: &[i32], next: &[u32], path: &[u32], chars: &[char], boundary: &[bool], k: usize) -> Vec<(String, i32)> {
        let n = chars.len();
        let base = path.iter().map(|&p| best[p as usize].saturating_add(beta[p as usize])).min().unwrap_or(0);
        // seg_from[pos] = index of the best-path segment that starts at pos.
        let mut seg_from = vec![usize::MAX; n + 1];
        for (i, &p) in path.iter().enumerate() {
            seg_from[nodes[p as usize].s as usize] = i;
        }
        let mut order: Vec<(i32, u32)> = (0..nodes.len())
            .filter_map(|i| {
                let t = best[i].saturating_add(beta[i]);
                (t < INF).then_some((t, i as u32))
            })
            .collect();
        order.sort_unstable();
        let first = self.path_text(nodes, path, chars, boundary);
        let mut seen = std::collections::HashSet::new();
        seen.insert(first.clone());
        let mut out = vec![(first, 0)];
        let mut sent: Vec<u32> = Vec::new();
        for &(t, v) in &order {
            if out.len() >= k {
                break;
            }
            sent.clear();
            let mut c = v;
            while c != u32::MAX {
                sent.push(c);
                c = back[c as usize];
            }
            sent.reverse();
            if nodes[sent[0] as usize].s != 0 {
                continue;
            }
            let mut c = v;
            loop {
                let e = nodes[c as usize].e as usize;
                if e >= n {
                    break;
                }
                if seg_from[e] != usize::MAX {
                    sent.extend_from_slice(&path[seg_from[e]..]);
                    break;
                }
                c = next[c as usize];
                if c == u32::MAX {
                    break;
                }
                sent.push(c);
            }
            if nodes[*sent.last().unwrap() as usize].e as usize != n {
                continue;
            }
            let text = self.path_text(nodes, &sent, chars, boundary);
            if seen.insert(text.clone()) {
                out.push((text, t - base));
            }
        }
        out
    }

    fn path_text(&self, nodes: &[Node], seq: &[u32], chars: &[char], boundary: &[bool]) -> String {
        self.render(nodes, seq, chars, boundary).1
    }

    /// Output of a node sequence: each node's text, and the joined sentence.
    /// - Punctuation typed as `. , ? !` is Japanese (。、？！) in a Japanese
    ///   sentence (see `is_ja_sentence`) and stays ASCII in an English one, also
    ///   around a Japanese term. Inside a token it is always ASCII.
    /// - Neighbouring English words get a space (typed or not). A typed space
    ///   is also kept between any two non-Japanese pieces ("by 5pm",
    ///   "Let's meet", "at 3:30") and after ASCII sentence punctuation.
    ///   Typed spaces next to Japanese are dropped in a Japanese sentence, as
    ///   Japanese is written; an English sentence keeps them. Never
    ///   after 。 or 、, which bring their own.
    fn render(&self, nodes: &[Node], seq: &[u32], chars: &[char], boundary: &[bool]) -> (Vec<String>, String) {
        let m = seq.len();
        let nd = |i: usize| &nodes[seq[i] as usize];
        let mut pieces: Vec<String> = (0..m).map(|i| self.node_text(nd(i), chars)).collect();
        // A typed "-" is the long vowel ー only right after Japanese
        // (ra-men → ラーメン). At the start, after a space, or after English it
        // is a dash and stays as typed (git commit -m, ls -la).
        let is_ja: Vec<bool> = (0..m)
            .map(|i| {
                let n = nd(i);
                let (s, e) = (n.s as usize, n.e as usize);
                let dash = chars[s..e].iter().all(|&c| c == '-');
                let after_ja = i > 0 && !boundary[s] && matches!(nd(i - 1).kind, Kind::Ja | Kind::Kana);
                if matches!(n.kind, Kind::Ja | Kind::Kana) && dash && !after_ja {
                    pieces[i] = chars[s..e].iter().collect();
                    return false;
                }
                matches!(n.kind, Kind::Ja | Kind::Kana)
            })
            .collect();
        let ja_at = |i: usize| is_ja[i];
        // Punctuation inside a token (example.com, 3.5).
        let in_token = |i: usize| {
            let s = nd(i).s as usize;
            i > 0
                && !ja_at(i - 1)
                && s > 0
                && chars[s - 1].is_ascii_alphanumeric()
                && s + 1 < chars.len()
                && !boundary[s + 1]
                && chars[s + 1].is_ascii_alphanumeric()
        };
        // Which sentences are Japanese. A sentence ends at . ? ! (typed).
        let mut ja_sentence = vec![false; m];
        let mut a = 0;
        for i in 0..m {
            let ends = nd(i).kind == Kind::Sym && matches!(chars[nd(i).s as usize], '.' | '?' | '!') && !in_token(i);
            if ends || i + 1 == m {
                let ja = self.is_ja_sentence(nodes, &seq[a..=i], &is_ja[a..=i]);
                ja_sentence[a..=i].iter_mut().for_each(|x| *x = ja);
                a = i + 1;
            }
        }
        for i in 0..m {
            if nd(i).kind != Kind::Sym {
                continue;
            }
            let s = nd(i).s as usize;
            // VN + JP: a Vietnamese sentence with a Japanese term stays
            // Vietnamese, so punctuation is Japanese only right after
            // Japanese, and before a typed space only when Japanese follows
            // ("…gozaimasu." -> 。, "kanojo ha, kare" -> 、, but
            // "yoroshiku…, em" keeps ", ").
            let ja_punct = if self.word_lang == WordLang::Vietnamese {
                let space_after = i + 1 < m && boundary[nd(i + 1).s as usize];
                i > 0 && ja_at(i - 1) && (!space_after || ja_at(i + 1))
            } else {
                ja_sentence[i] || (i > 0 && ja_at(i - 1) && i + 1 < m && ja_at(i + 1))
            };
            if in_token(i) || !ja_punct {
                pieces[i] = chars[s].to_string();
            }
        }
        let non_ja = |i: usize, piece: &str| !ja_at(i) && !(nd(i).kind == Kind::Sym && !piece.is_ascii());
        let split_token = self.split_tokens(nodes, seq, chars, boundary);
        // EN + JA, in an English sentence: whether Japanese grammar holds the two
        // together, so that a typed space goes ("このidea"). A Japanese term
        // keeps its spaces ("at 新宿駅 today").
        let attached = |i: usize| {
            let (l, r) = (nd(i - 1).rid, nd(i).lid);
            match (ja_at(i - 1), ja_at(i)) {
                (true, true) => true,
                (true, false) => is_particle(l) || is_modifier(l),
                (false, true) => is_particle(r) || is_predicate(r),
                (false, false) => false,
            }
        };
        let mut text = String::new();
        for i in 0..m {
            if i > 0 {
                let (l, r) = (nd(i - 1), nd(i));
                let typed = boundary[r.s as usize];
                let l_sentence_end = l.kind == Kind::Sym && matches!(pieces[i - 1].as_str(), "." | "?" | "!");
                let space = if self.word_lang == WordLang::Vietnamese {
                    // Vietnamese keeps typed spaces next to Vietnamese words,
                    // kept-as-typed words and after ASCII punctuation, also
                    // around Japanese terms; elsewhere the EN + JA rule applies.
                    let viet = |k: Kind| self.is_word(k) || k == Kind::Lit;
                    let ascii_punct = l.kind == Kind::Sym && pieces[i - 1].is_ascii();
                    (self.is_word(l.kind) && self.is_word(r.kind))
                        || (typed && (viet(l.kind) || viet(r.kind) || ascii_punct) && !(r.kind == Kind::Sym && !pieces[i].is_ascii()))
                        || (typed && non_ja(i - 1, &pieces[i - 1]) && (non_ja(i, &pieces[i]) || l_sentence_end))
                } else {
                    (self.is_word(l.kind) && self.is_word(r.kind) && !split_token[i])
                        || (typed && non_ja(i - 1, &pieces[i - 1]) && (non_ja(i, &pieces[i]) || l_sentence_end))
                        || (typed && !ja_sentence[i] && !attached(i) && !matches!(pieces[i - 1].as_str(), "。" | "、"))
                };
                if space {
                    text.push(' ');
                }
            }
            text.push_str(&pieces[i]);
        }
        (pieces, text)
    }

    /// Whether a sentence is Japanese with English words in it, rather than
    /// English with Japanese terms: it ends in Japanese grammar (…です, …て; more
    /// than one word of it if the sentence is long), or particles tie its English
    /// words together and Japanese is at least half.
    fn is_ja_sentence(&self, nodes: &[Node], seq: &[u32], is_ja: &[bool]) -> bool {
        let nd = |i: usize| &nodes[seq[i] as usize];
        let ja = is_ja.iter().filter(|&&x| x).count();
        let words = (0..seq.len()).filter(|&i| self.is_word(nd(i).kind)).count();
        if ja == 0 || words == 0 {
            return ja > 0;
        }
        let last = (0..seq.len()).rev().find(|&i| nd(i).kind != Kind::Sym);
        if (ja > 1 || words <= 4) && last.is_some_and(|i| is_ja[i] && (is_predicate(nd(i).rid) || is_particle(nd(i).rid))) {
            return true;
        }
        let tied = (0..seq.len()).any(|i| {
            is_ja[i]
                && ((i > 0 && self.is_word(nd(i - 1).kind) && is_particle(nd(i).lid))
                    || (i + 1 < seq.len() && self.is_word(nd(i + 1).kind) && is_particle(nd(i).rid)))
        });
        tied && ja >= words
    }

    /// For each node, whether it continues an English token that the words were
    /// typed around with spaces. Such a token stays in one piece, as typed
    /// (roadmap, localization): the user puts the spaces. Letters typed without
    /// any spaces are still split into words ("onemoretime"), but not at an
    /// unknown one.
    fn split_tokens(&self, nodes: &[Node], seq: &[u32], chars: &[char], boundary: &[bool]) -> Vec<bool> {
        let mut out = vec![false; seq.len()];
        let unknown = |ni: u32| {
            let word = &chars[nodes[ni as usize].s as usize..nodes[ni as usize].e as usize];
            word.iter().all(|c| c.is_ascii_lowercase()) && !self.dict.english.contains_key(word.iter().collect::<String>().as_str())
        };
        let mut a = 0;
        while a < seq.len() {
            let mut b = a + 1;
            if self.is_word(nodes[seq[a] as usize].kind) {
                while b < seq.len() && self.is_word(nodes[seq[b] as usize].kind) && !boundary[nodes[seq[b] as usize].s as usize] {
                    b += 1;
                }
                let (s, e) = (nodes[seq[a] as usize].s as usize, nodes[seq[b - 1] as usize].e as usize);
                if b - a > 1 && Self::whole_token(chars, boundary, s, e) {
                    out[a + 1..b].iter_mut().for_each(|x| *x = true);
                } else {
                    for i in a + 1..b {
                        out[i] = unknown(seq[i - 1]) || unknown(seq[i]);
                    }
                }
            }
            a = b;
        }
        out
    }

    /// Backward pass: `beta[m]` = cheapest way from node m to the end of the
    /// input (POS connections, the English chain bonus and the short-English
    /// tail penalty; no word-pair costs). `next[m]` is the successor node that
    /// gives it (`u32::MAX` at the end of the input).
    #[allow(clippy::too_many_arguments)]
    fn backward(&self, nodes: &[Node], starts: &[Vec<u32>], ends: &[Vec<u32>], best: &[i32], n: usize, chars: &[char], sp: &[bool]) -> (Vec<i32>, Vec<u32>) {
        const NONE: (i32, u32) = (INF, u32::MAX);
        let cn = self.dict.conn_n;
        let chain = self.word_chain_bonus();
        let tail = self.word_tail_penalty();
        let mut beta = vec![INF; nodes.len()];
        let mut next = vec![u32::MAX; nodes.len()];
        for &ni in &ends[n] {
            if best[ni as usize] < INF {
                let short = if self.is_short_word(&nodes[ni as usize], chars, sp) { tail } else { 0 };
                beta[ni as usize] = self.dict.conn(nodes[ni as usize].rid, POS_BOS) + short;
            }
        }
        // succ[lid] = (cheapest cost+beta over non-English successors, over English ones), each with its node.
        let mut succ: Vec<((i32, u32), (i32, u32))> = vec![(NONE, NONE); cn];
        let mut lids: Vec<u16> = Vec::new();
        // Per right-POS of predecessors: (best for a non-English pred, for an English pred).
        let mut rid_val: Vec<((i32, u32), (i32, u32))> = vec![(NONE, NONE); cn];
        let mut rids: Vec<u16> = Vec::new();
        for e in (1..n).rev() {
            for &k in &starts[e] {
                let nd = &nodes[k as usize];
                let b = beta[k as usize];
                if b >= INF || best[k as usize] >= INF {
                    continue;
                }
                let v = nd.cost + b;
                let slot = &mut succ[nd.lid as usize];
                if slot.0 .0 == INF && slot.1 .0 == INF {
                    lids.push(nd.lid);
                }
                let side = if self.is_word(nd.kind) { &mut slot.1 } else { &mut slot.0 };
                if v < side.0 {
                    *side = (v, k);
                }
            }
            for &m in &ends[e] {
                if best[m as usize] >= INF {
                    continue;
                }
                let md = &nodes[m as usize];
                let en = self.is_word(md.kind);
                if en && tail > 0 && self.is_short_word(md, chars, sp) {
                    // Rare: score directly (non-English successors pay the tail).
                    let mut bm = NONE;
                    for &l in &lids {
                        let ((a, an), (b, bn)) = succ[l as usize];
                        let c = self.dict.conn(md.rid, l);
                        let v = c.saturating_add(a).saturating_add(tail);
                        if v < bm.0 {
                            bm = (v, an);
                        }
                        if b < INF && c + b - chain < bm.0 {
                            bm = (c + b - chain, bn);
                        }
                    }
                    beta[m as usize] = bm.0;
                    next[m as usize] = bm.1;
                    continue;
                }
                let slot = rid_val[md.rid as usize];
                let cached = if en { slot.1 } else { slot.0 };
                let v = if cached.0 != INF {
                    cached
                } else {
                    let mut bm = NONE;
                    for &l in &lids {
                        let ((a, an), (b, bn)) = succ[l as usize];
                        let c = self.dict.conn(md.rid, l);
                        let v = c.saturating_add(a);
                        if v < bm.0 {
                            bm = (v, an);
                        }
                        if b < INF {
                            let v = c + b - if en { chain } else { 0 };
                            if v < bm.0 {
                                bm = (v, bn);
                            }
                        }
                    }
                    let s = &mut rid_val[md.rid as usize];
                    if s.0 .0 == INF && s.1 .0 == INF {
                        rids.push(md.rid);
                    }
                    if en {
                        s.1 = bm;
                    } else {
                        s.0 = bm;
                    }
                    bm
                };
                beta[m as usize] = v.0;
                next[m as usize] = v.1;
            }
            for &l in &lids {
                succ[l as usize] = (NONE, NONE);
            }
            lids.clear();
            for &r in &rids {
                rid_val[r as usize] = (NONE, NONE);
            }
            rids.clear();
        }
        (beta, next)
    }

    fn same_output(&self, a: &Node, b: &Node) -> bool {
        match (&a.out, &b.out) {
            (Out::Entry(x, _), Out::Entry(y, _)) => self.dict.entries[*x as usize].sid == self.dict.entries[*y as usize].sid,
            (Out::Span, Out::Span) | (Out::Vi, Out::Vi) => true,
            (Out::User(x, _), Out::User(y, _)) => self.user.items[*x as usize].surface == self.user.items[*y as usize].surface,
            (Out::Kana(x), Out::Kana(y)) => x == y,
            (Out::KanaChar(x), Out::KanaChar(y)) => x == y,
            (Out::Str(x), Out::Str(y)) => x == y,
            (Out::User(x, _), _) => {
                let s = &self.user.items[*x as usize].surface;
                // compare against the other node's text without allocation where possible
                match &b.out {
                    Out::Entry(y, _) => self.dict.surface(&self.dict.entries[*y as usize]) == s,
                    _ => false,
                }
            }
            (_, Out::User(y, _)) => {
                let s = &self.user.items[*y as usize].surface;
                match &a.out {
                    Out::Entry(x, _) => self.dict.surface(&self.dict.entries[*x as usize]) == s,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Debug: cost breakdown of a given segmentation, written as
    /// `["zenbu=全部", "hashira=走ら", ...]` (typed text = surface, in order,
    /// covering the whole input with spaces removed). Returns per-segment
    /// lines and the total, using the cheapest matching node for each part.
    pub fn explain(&self, input: &str, parts: &[&str]) -> Result<(Vec<String>, i32), String> {
        let (_, nodes, chars) = self.run(input, false);
        let sp = Self::space_marks(input);
        let mut spans = Vec::new();
        let mut pos = 0;
        for part in parts {
            let (typed, surf) = part.split_once('=').ok_or_else(|| format!("bad part {part}"))?;
            let len = typed.chars().count();
            spans.push((pos, pos + len, surf.to_string()));
            pos += len;
        }
        if pos != chars.len() {
            return Err(format!("parts cover {pos} chars, input has {}", chars.len()));
        }
        // dp over the candidate nodes of each part
        let cands: Vec<Vec<usize>> = spans
            .iter()
            .map(|(s, e, t)| {
                (0..nodes.len())
                    .filter(|&i| {
                        let nd = &nodes[i];
                        nd.s as usize == *s && nd.e as usize == *e && self.node_text(nd, &chars) == *t
                    })
                    .collect()
            })
            .collect();
        if let Some(i) = cands.iter().position(|c| c.is_empty()) {
            return Err(format!("no lattice node for part {}", parts[i]));
        }
        let lmd = |a: &Node, b: &Node| {
            self.lm.as_ref().map_or(0, |lm| {
                let (sa, sb) = (self.node_sid(a), self.node_sid(b));
                if lm.known(sb, &self.lm_params) {
                    lm.delta(sa, sb, &self.lm_params)
                } else {
                    0
                }
            })
        };
        let link = |a: &Node, b: &Node| {
            let chain = if self.is_word(a.kind) && self.is_word(b.kind) { -self.word_chain_bonus() } else { 0 };
            let tail = if !self.is_word(b.kind) && self.is_short_word(a, &chars, &sp) { self.word_tail_penalty() } else { 0 };
            let pair = match (self.word_lm(), self.is_word(a.kind) && self.is_word(b.kind)) {
                (Some(elm), true) => {
                    let mut buf = String::new();
                    let (ia, ib) = (self.word_id(a, &chars, &mut buf), self.word_id(b, &chars, &mut buf));
                    self.word_pair(elm, ia, ib)
                }
                _ => 0,
            };
            self.dict.conn(a.rid, b.lid) + chain + tail + pair + lmd(a, b)
        };
        let mut dp: Vec<Vec<(i32, usize)>> = Vec::new();
        for (i, c) in cands.iter().enumerate() {
            let row = c
                .iter()
                .map(|&ni| {
                    let nd = &nodes[ni];
                    if i == 0 {
                        (self.dict.conn(POS_BOS, nd.lid) + nd.cost, usize::MAX)
                    } else {
                        cands[i - 1]
                            .iter()
                            .enumerate()
                            .map(|(j, &pi)| (dp[i - 1][j].0 + link(&nodes[pi], nd) + nd.cost, j))
                            .min()
                            .unwrap()
                    }
                })
                .collect();
            dp.push(row);
        }
        let last = cands.len() - 1;
        let (total, mut j) = (0..cands[last].len())
            .map(|j| {
                let nd = &nodes[cands[last][j]];
                let tail = if self.is_short_word(nd, &chars, &sp) { self.word_tail_penalty() } else { 0 };
                (dp[last][j].0 + self.dict.conn(nd.rid, POS_BOS) + tail, j)
            })
            .min()
            .unwrap();
        let mut picked = vec![0usize; cands.len()];
        for i in (0..cands.len()).rev() {
            picked[i] = cands[i][j];
            j = dp[i][j].1;
        }
        let mut lines = Vec::new();
        let mut gap_total = 0;
        for i in 0..picked.len() {
            let nd = &nodes[picked[i]];
            let (conn, lm) = if i == 0 {
                (self.dict.conn(POS_BOS, nd.lid), 0)
            } else {
                let p = &nodes[picked[i - 1]];
                (self.dict.conn(p.rid, nd.lid), lmd(p, nd))
            };
            let gap = match (&self.lm, i >= 2) {
                (Some(lm), true) => lm.delta_skip(self.node_sid(&nodes[picked[i - 2]]), self.node_sid(nd), &self.lm_params),
                _ => 0,
            };
            gap_total += gap;
            lines.push(format!(
                "{:<10} {:?} pos {}/{} word {:>6} conn {:>6} pair {:>6} gap {:>6}",
                spans[i].2, nd.kind, nd.lid, nd.rid, nd.cost, conn, lm, gap
            ));
        }
        lines.push(format!("(gap pairs add {gap_total})"));
        Ok((lines, total + gap_total))
    }

    /// Whether `keys` can be typed for exactly these kana.
    pub fn spells(&self, keys: &str, kana: &str) -> bool {
        fn from(romaji: &Romaji, keys: &[char], pos: usize, kana: &str) -> bool {
            if pos == keys.len() || kana.is_empty() {
                return pos == keys.len() && kana.is_empty();
            }
            let mut steps = Vec::new();
            romaji.steps(keys, pos, keys.len(), &mut steps);
            steps.iter().any(|(n, k)| {
                let rest = match k {
                    Kana::S(s) => kana.strip_prefix(s),
                    Kana::C(c) => kana.strip_prefix(*c),
                };
                rest.is_some_and(|rest| from(romaji, keys, pos + n, rest))
            })
        }
        let keys: Vec<char> = keys.chars().collect();
        let kana: String = kana.chars().map(crate::romaji::kata_to_hira).collect();
        from(&self.romaji, &keys, 0, &kana)
    }

    /// Learn that the typed span `[start, end)` (positions with spaces removed)
    /// of `input` should become `surface`. The bonus is raised only until the
    /// pick wins in this sentence, plus a small margin.
    pub fn learn(&mut self, input: &str, start: usize, end: usize, surface: &str) -> bool {
        let (conv, nodes, chars) = self.run(input, false);
        if start >= end || end > chars.len() || surface.is_empty() {
            return false;
        }
        let key: String = chars[start..end].iter().map(|c| c.to_ascii_lowercase()).collect();
        let mut prev = conv.segments.iter().find(|g| g.end == start).map(|g| g.text.clone());
        // Short words that are both English and Japanese (to, no, a): the pick
        // holds only after this previous word. Picking the other reading
        // later in the same place first drops the earlier pick; if that is
        // enough, nothing new is stored.
        let ctx_only = self.ctx_only_key(&key);
        if ctx_only {
            let here = prev.clone().unwrap_or_else(|| "^".to_string());
            for it in self.user.items.iter_mut() {
                if it.ctx_only && !it.removed && it.key == key && it.surface != surface {
                    it.ctx.retain(|(c, _)| *c != here);
                    if it.ctx.is_empty() {
                        it.removed = true;
                    }
                }
            }
            let c = self.convert(input, false);
            if c.segments.iter().any(|g| g.start == start && g.end == end && g.text == surface) {
                return true;
            }
            prev = Some(here);
        }
        let found = nodes
            .iter()
            .filter(|nd| {
                nd.s as usize == start
                    && nd.e as usize == end
                    && !matches!(nd.out, Out::User(..))
                    && self.node_text(nd, &chars) == surface
            })
            .min_by_key(|nd| nd.cost);
        let (kind, lid, rid, base) = match found {
            Some(nd) => (nd.kind, nd.lid, nd.rid, nd.cost),
            None if surface.is_ascii() => (self.word_kind(), POS_NOUN, POS_NOUN, self.params.learn_new_base),
            None => {
                // Hiragana/katakana or a new word: borrow POS from the best
                // dictionary node on the same span if there is one.
                let alt = nodes
                    .iter()
                    .filter(|nd| nd.s as usize == start && nd.e as usize == end && nd.kind == Kind::Ja)
                    .min_by_key(|nd| nd.cost);
                match alt {
                    Some(nd) => (Kind::Ja, nd.lid, nd.rid, nd.cost + LEARN_SPELLING),
                    None => (Kind::Ja, POS_NOUN, POS_NOUN, self.params.learn_new_base),
                }
            }
        };
        // Kanji picked after kana: the word is no longer wanted in kana, also
        // where the kana were picked. (Two kanji can both be right: 機能, 昨日.)
        if kind == Kind::Ja && !is_kana(surface) {
            for it in self.user.items.iter_mut().filter(|it| it.key == key && it.kind == Kind::Ja && is_kana(&it.surface)) {
                it.removed = true;
            }
        }
        let step = self.params.learn_step;
        let id = self.user.record(&key, surface, kind, lid, rid, base, step, prev.as_deref());
        if ctx_only {
            self.user.items[id].ctx_only = true;
        }
        for _ in 0..(self.params.learn_max / step.max(1)) {
            let c = self.convert(input, false);
            if c.segments.iter().any(|g| g.start == start && g.end == end && g.text == surface) {
                self.user.items[id].bonus += self.params.learn_margin;
                return true;
            }
            if self.user.items[id].bonus >= self.params.learn_max {
                break;
            }
            self.user.items[id].bonus += step;
        }
        false
    }

    #[inline]
    fn node_sid(&self, nd: &Node) -> u32 {
        match nd.out {
            Out::Entry(ei, _) => self.dict.entries[ei as usize].sid,
            Out::User(_, sid) => sid,
            Out::Span | Out::Vi if self.is_word(nd.kind) && self.lm_en_class => match &self.lm {
                Some(lm) if nd.lid == POS_SAHEN => lm.class_sahen(),
                Some(lm) => lm.class_noun(),
                None => crate::lm::NO_SID,
            },
            _ => crate::lm::NO_SID,
        }
    }

    /// Word-pair cost of `nd` after predecessor `pn` (including the word
    /// before `pn` for the one-word-gap pairs).
    #[inline]
    fn pair_cost(&self, lm: &Lm, nodes: &[Node], back: &[u32], pn: u32, sid: u32) -> i32 {
        let mut d = lm.delta(self.node_sid(&nodes[pn as usize]), sid, &self.lm_params);
        let pp = back[pn as usize];
        if pp != u32::MAX {
            d += lm.delta_skip(self.node_sid(&nodes[pp as usize]), sid, &self.lm_params);
        }
        d
    }

    fn node_text(&self, nd: &Node, chars: &[char]) -> String {
        match nd.out {
            Out::Entry(ei, _) => self.dict.surface(&self.dict.entries[ei as usize]).to_string(),
            Out::Span => chars[nd.s as usize..nd.e as usize].iter().collect(),
            Out::Kana(s) => s.to_string(),
            Out::KanaChar(c) => c.to_string(),
            Out::Str(s) => s.to_string(),
            Out::User(id, _) => {
                let surface = &self.user.items[id as usize].surface;
                with_capitals(surface, &chars[nd.s as usize..nd.e as usize])
            }
            Out::Vi => self.vi_text(chars, nd.s as usize, nd.e as usize),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn candidates(
        &self,
        nodes: &[Node],
        starts: &[u32],
        e: u16,
        prev_rid: u16,
        prev_sid: u32,
        next_lid: u16,
        chars: &[char],
        reading: &str,
    ) -> Vec<String> {
        let mut scored: Vec<(i32, String)> = starts
            .iter()
            .map(|&i| &nodes[i as usize])
            .filter(|nd| nd.e == e && nd.kind != Kind::Lit)
            .map(|nd| {
                let lmd = self.lm.as_ref().map_or(0, |lm| lm.delta(prev_sid, self.node_sid(nd), &self.lm_params));
                let sc = self.dict.conn(prev_rid, nd.lid) + nd.cost + self.dict.conn(nd.rid, next_lid) + lmd;
                (sc, self.node_text(nd, chars))
            })
            .collect();
        scored.sort_by_key(|x| x.0);
        let mut out: Vec<String> = Vec::new();
        for (_, t) in scored {
            if !out.contains(&t) {
                out.push(t);
            }
            if out.len() >= 12 {
                break;
            }
        }
        if !reading.is_empty() {
            for extra in [reading.to_string(), hira_to_kata(reading)] {
                if !out.contains(&extra) {
                    out.push(extra);
                }
            }
        }
        out
    }
}
