//! English: words kept as typed next to Japanese, and the rules that decide
//! when typed letters are English (word list, spaces, short words, chains).

use super::*;

/// English tuning parameters.
#[derive(Clone, Debug)]
pub struct EnParams {
    /// English word cost = base + log * ln(rank + 2)
    pub base: i32,
    pub log: f32,
    /// Added when the English span could also be read as romaji.
    pub parsable_penalty: i32,
    /// Extra cost for the サ変 variant of an English word.
    pub sahen_extra: i32,
    /// Unknown ASCII word (not in English list, not romaji): base + per char.
    pub unk_base: i32,
    pub unk_char: i32,
    /// The same for an unknown word that fills a whole token of spaced text.
    /// The space on both sides says the letters belong together (navigated,
    /// typography), so it is cheaper than one found inside running romaji.
    pub unk_token_base: i32,
    pub unk_token_char: i32,
    /// Literal span containing uppercase (APIs, iPhone, GitHub).
    pub upper_base: i32,
    pub upper_lower_char: i32,
    /// Bonus when an English word directly follows another English word
    /// ("good idea", "machine learning").
    pub chain_bonus: i32,
    /// Bonus for an English word when the sentence already has an English
    /// word earlier on the path: the user is typing in mixed mode.
    pub context_bonus: i32,
    /// Penalty when an orphaned Japanese piece (at the start, or right after
    /// English, a number or a symbol) and the English word right after it
    /// together spell a known English word (の+where = nowhere, ご+at = goat):
    /// the user almost certainly typed the long word. A piece attached to
    /// Japanese before it (明日の + where) is left alone.
    pub split_penalty: i32,
    /// Short English function words that also read as romaji (a, I, no, to,
    /// in...). They enter the lattice as English, but pay
    /// `short_tail_penalty` unless the next word is English too, so
    /// "no one" / "a lot" can stay English while 明日の+meeting keeps の.
    /// Words that do not read as romaji are ignored here (they are always
    /// English already).
    pub short_words: Vec<String>,
    /// Extra cost on every short English node.
    pub short_extra: i32,
    /// Charged when a short English word is followed by a non-English word
    /// or ends the sentence.
    pub short_tail_penalty: i32,
    /// Spaces as an English signal. Japanese is typed without spaces, so a
    /// known English word that fills a whole space-delimited token ("no" in
    /// "kyouha no one ga") gets `token_bonus`, and a short English word in
    /// that position does not pay the tail penalty.
    /// `token_mode`: 0 = off; 1 = a typed space on both sides; 2 = the start
    /// or end of the input also counts as a side, with at least one typed
    /// space.
    pub token_bonus: i32,
    pub token_mode: u8,
    /// Added for a word of 4 or more letters between two spaced words that can
    /// only be English ("can demo it", "in dark mode, with"), which でも and
    /// the like would otherwise win on being so frequent.
    pub between_bonus: i32,
    /// Only English words at least this common (list rank below this) get
    /// `token_bonus`: the list also holds romanised Japanese (ashita, sensei).
    pub token_max_rank: u32,
    /// Short English words that are also Japanese particles (no = の,
    /// to = と, he = へ). They are English only as a whole space-delimited
    /// token; attached to a word ("meetingto lunch") they stay particles.
    pub short_iso_only: Vec<String>,
    /// `token_bonus` for those particle-like words. Smaller, so that after a
    /// noun ("API no response") の can still win on grammar.
    pub token_bonus_particle: i32,
    /// With an English word-pair model: an English→English step where either
    /// word is particle-like (no, to, he) gets no flat chain bonus; the pair
    /// score, weighted by `pair_k_particle`, decides instead ("nice to
    /// meet" vs "meeting to lunch"). Other English pairs keep the chain bonus
    /// and add the pair score weighted by `pair_k`.
    pub pair_k: f32,
    pub pair_k_particle: f32,
    /// Flat cost on a particle-like English step, replacing the chain bonus.
    pub particle_step: i32,
    /// With the pair model, particle-like words may be English without
    /// spaces too ("daytospeak"); the pair score has to carry them.
    pub particle_unspaced: bool,
    /// Longest English word tried, in letters.
    pub max_len: usize,
}

impl Default for EnParams {
    fn default() -> Self {
        EnParams {
            base: 2500,
            log: 450.0,
            parsable_penalty: 2500,
            sahen_extra: 300,
            unk_base: 6000,
            unk_char: 1500,
            unk_token_base: 6000,
            unk_token_char: 900,
            upper_base: 3000,
            upper_lower_char: 2500,
            chain_bonus: 2500,
            context_bonus: 800,
            split_penalty: 3000,
            short_words: DEFAULT_SHORT_EN.split_whitespace().map(String::from).collect(),
            short_extra: 0,
            short_tail_penalty: 3000,
            token_bonus: 3000,
            token_mode: 2,
            between_bonus: 3000,
            token_max_rank: 20000,
            short_iso_only: ["no", "to", "he"].iter().map(|w| w.to_string()).collect(),
            token_bonus_particle: 1000,
            pair_k: 200.0,
            pair_k_particle: 1200.0,
            particle_step: -1500,
            particle_unspaced: true,
            max_len: 30,
        }
    }
}

/// English as the word language: its parameters and word-pair model. The
/// word list itself lives in the dictionary pack (`Dict::english`).
pub struct English {
    pub params: EnParams,
    /// English word-pair model (ids are English-list ranks).
    pub lm: Option<Lm>,
    pub lm_params: LmParams,
}

impl Default for English {
    fn default() -> Self {
        English {
            params: EnParams::default(),
            lm: None,
            lm_params: LmParams { k: 1.0, k_skip: 0.0, lo: -1.0, hi: 4.0, min_count: 20 },
        }
    }
}

impl Engine {
    pub(super) fn en_cost(&self, rank: u32) -> i32 {
        self.en.params.base + (self.en.params.log * ((rank as f32) + 2.0).ln()) as i32
    }

    /// English-list id of an English node, and whether it is particle-like.
    pub(super) fn en_id(&self, nd: &Node, chars: &[char], buf: &mut String) -> (u32, bool) {
        if nd.kind != Kind::En || !matches!(nd.out, Out::Span | Out::User(..)) {
            return (crate::lm::NO_SID, false);
        }
        buf.clear();
        buf.extend(chars[nd.s as usize..nd.e as usize].iter().map(|c| c.to_ascii_lowercase()));
        let id = self.dict.english.get(buf.as_str()).copied().unwrap_or(crate::lm::NO_SID);
        let particle = buf.len() <= 2 && self.en.params.short_iso_only.iter().any(|w| w == buf);
        (id, particle)
    }

    /// Extra cost of English word `b` right after English word `a`, on top
    /// of the flat chain bonus (which the caller has already applied).
    #[inline]
    pub(super) fn en_pair(&self, lm: &Lm, a: (u32, bool), b: (u32, bool)) -> i32 {
        let p = &self.en.params;
        let raw = lm.delta(a.0, b.0, &self.en.lm_params) as f32; // = -clamped PMI
        if a.1 || b.1 {
            p.chain_bonus + p.particle_step + (raw * p.pair_k_particle) as i32
        } else {
            (raw * p.pair_k) as i32
        }
    }

    /// The typed letters [s, e) as English: one known word, or up to three
    /// common words ("tobe" -> "to be"), or else exactly as typed.
    pub(super) fn en_reading(&self, chars: &[char], s: usize, e: usize) -> Option<String> {
        let span = &chars[s..e];
        if span.is_empty() || !span.iter().all(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        let typed: String = span.iter().collect();
        let lower = typed.to_ascii_lowercase();
        if self.dict.english.contains_key(lower.as_str()) || span.iter().any(|c| c.is_ascii_uppercase()) {
            return Some(typed);
        }
        // best[i] = (cost, words, split point) for the first i letters
        let n = lower.len();
        if n > 16 {
            return Some(typed);
        }
        let mut best = [None::<(i32, u8, usize)>; 17];
        best[0] = Some((0, 0, 0));
        for i in 0..n {
            let Some((c, w, _)) = best[i] else { continue };
            if w >= 3 {
                continue;
            }
            for j in i + 1..=n.min(i + 8) {
                if let Some(&rank) = self.dict.english.get(&lower[i..j]) {
                    if rank < 5000 {
                        let v = c + self.en_cost(rank) + 2000;
                        if best[j].is_none_or(|b| v < b.0) {
                            best[j] = Some((v, w + 1, i));
                        }
                    }
                }
            }
        }
        if best[n].is_none() {
            return Some(typed);
        }
        let mut cuts = Vec::new();
        let mut j = n;
        while j > 0 {
            let i = best[j].unwrap().2;
            cuts.push((i, j));
            j = i;
        }
        cuts.reverse();
        Some(cuts.iter().map(|&(i, j)| &typed[i..j]).collect::<Vec<_>>().join(" "))
    }

    /// Whether a pick for this typed key is learned only for the word before
    /// it (short words that are both English and Japanese).
    pub(super) fn en_ctx_only_key(&self, key: &str) -> bool {
        key.len() <= 2 && self.en.params.short_words.iter().any(|w| w == key)
    }

    /// Whether [s, e) is a whole space-delimited token (see `token_mode`). A
    /// bracket or quote may take the place of one of the spaces: (the new one).
    pub(super) fn isolated(&self, chars: &[char], s: usize, e: usize, sp: &[bool]) -> bool {
        let n = sp.len() - 1;
        let wrap = |c: char| matches!(c, '(' | ')' | '[' | ']' | '"');
        if self.en.params.token_mode == 2 && ((sp[s] && e < n && wrap(chars[e])) || (sp[e] && s > 0 && wrap(chars[s - 1]))) {
            return true;
        }
        match self.en.params.token_mode {
            1 => sp[s] && sp[e],
            2 => (sp[s] || s == 0) && (sp[e] || e == n) && (sp[s] || sp[e]),
            _ => false,
        }
    }

    /// Whether a common English word starts with `letters`.
    pub fn begins_english(&self, letters: &str) -> bool {
        let letters = letters.to_ascii_lowercase();
        let i = self.common_words.partition_point(|w| **w < *letters);
        self.common_words.get(i).is_some_and(|w| w.starts_with(&letters))
    }

    /// Whether `word` is in the English word list at all.
    pub fn is_english(&self, word: &str) -> bool {
        self.dict.english.contains_key(word.to_ascii_lowercase().as_str())
    }

    /// Whether `word` is a common English word.
    pub fn is_common_english(&self, word: &str) -> bool {
        self.dict.english.get(word.to_ascii_lowercase().as_str()).is_some_and(|&rank| rank < COMMON_RANK)
    }

    /// Whether the token starting at `s` is an article or the like. "to" before
    /// one is English ("email to a client"); と never comes before one.
    fn before_determiner(chars: &[char], sp: &[bool], s: usize) -> bool {
        let e = (s..chars.len()).find(|&i| (i > s && sp[i]) || !chars[i].is_ascii_alphabetic()).unwrap_or(chars.len());
        let word: String = chars[s..e].iter().map(|c| c.to_ascii_lowercase()).collect();
        matches!(word.as_str(), "a" | "an" | "the" | "my" | "your" | "his" | "her" | "our" | "their" | "this" | "that" | "these" | "those" | "be")
    }

    /// The letters of the spaced words right before and after [s, e), and whether
    /// the one after may still go on (nothing was typed behind it yet).
    fn words_around(chars: &[char], sp: &[bool], s: usize, e: usize) -> Option<(String, String, bool)> {
        let n = chars.len();
        if s == 0 || !sp[s] || !sp[e] {
            return None;
        }
        let word = |r: std::ops::Range<usize>| -> String { chars[r].iter().filter(|c| c.is_ascii_alphabetic()).collect() };
        let before = (0..s).rev().find(|&i| i == 0 || sp[i]).unwrap_or(0);
        let after = (e + 1..n).find(|&i| sp[i]).unwrap_or(n);
        Some((word(before..s), word(e..after), after == n && (e == n || !sp[n])))
    }

    /// Whether both spaced words next to [s, e) can only be English.
    fn between_english(&self, chars: &[char], sp: &[bool], s: usize, e: usize) -> bool {
        let english = |w: &str| self.is_common_english(w) && !self.is_romaji(w);
        Self::words_around(chars, sp, s, e)
            .is_some_and(|(before, after, open)| english(&before) && (english(&after) || (open && self.begins_english(&after))))
    }

    /// A word after an English one, with a space behind it and nothing more yet:
    /// "demo " is not でも until the next word says so.
    fn last_after_english(&self, chars: &[char], sp: &[bool], s: usize, e: usize) -> bool {
        e == chars.len() && Self::words_around(chars, sp, s, e).is_some_and(|(before, ..)| self.is_common_english(&before))
    }

    /// "no" in "said no to the plan": のと never comes before a determiner.
    fn before_to_the(chars: &[char], sp: &[bool], s: usize) -> bool {
        chars[s..].starts_with(&['t', 'o']) && sp[s + 2] && Self::before_determiner(chars, sp, s + 2)
    }

    /// A short word after an English one, with the word that will decide between
    /// "to" and と not finished: it stays as typed until then.
    fn undecided(&self, chars: &[char], sp: &[bool], s: usize, e: usize) -> bool {
        Self::words_around(chars, sp, s, e)
            .is_some_and(|(before, after, open)| open && self.is_common_english(&before) && self.begins_english(&after))
    }

    /// Whether [s, e) is a whole word of spaced text: nothing but spaces and
    /// punctuation touches it, and at least one space was typed somewhere.
    /// The unit the guard works on, like a syllable in English + Vietnamese.
    pub(super) fn whole_token(chars: &[char], sp: &[bool], s: usize, e: usize) -> bool {
        let n = chars.len();
        (s == 0 || sp[s] || !chars[s - 1].is_alphanumeric()) && (e == n || sp[e] || !chars[e].is_alphanumeric()) && sp.contains(&true)
    }

    /// The end of the web address, e-mail address, or file name starting at `s`.
    /// It is kept as typed in every pair (example.com/a?b=1, main.rs).
    pub(super) fn address_end(chars: &[char], sp: &[bool], s: usize, lim: usize) -> Option<usize> {
        const ENDINGS: &[&str] = &[
            "com", "org", "net", "io", "dev", "app", "jp", "vn", "co", "ai", "html", "css", "js", "ts", "tsx", "py", "rs", "cs", "json", "yml",
            "yaml", "xml", "md", "txt", "exe", "zip", "pdf", "docx", "xlsx", "pptx", "csv", "png", "jpg", "sql", "sh", "ps1",
        ];
        if !chars[s].is_ascii_alphanumeric() || (s > 0 && !sp[s] && !matches!(chars[s - 1], '(' | '[' | '"' | '\'' | '<')) {
            return None;
        }
        let mut e = (s..lim).find(|&i| !chars[i].is_ascii() || matches!(chars[i], ')' | ']' | '"' | '\'' | '<' | '>')).unwrap_or(lim);
        while e > s && matches!(chars[e - 1], '.' | ',' | '?' | '!' | ':' | ';') {
            e -= 1;
        }
        let token: String = chars[s..e].iter().map(|c| c.to_ascii_lowercase()).collect();
        let host = token.split(['/', '?', '#', ':']).next().unwrap_or("");
        let named = host.rsplit_once('.').is_some_and(|(name, end)| !name.is_empty() && ENDINGS.contains(&end));
        let mail = token.split_once('@').is_some_and(|(name, host)| !name.is_empty() && host.contains('.'));
        (named || mail || token.contains("://")).then_some(e)
    }

    /// The end of the English contraction starting at `s` (don't, we're,
    /// o'clock, and names like Tanaka-san), which must run to the end of its token. Without this the
    /// apostrophe splits the word and romaji claims the pieces (ドンt, 店お'clock).
    pub(super) fn contraction_end(&self, chars: &[char], sp: &[bool], s: usize, lim: usize) -> Option<usize> {
        if s > 0 && !sp[s] && chars[s - 1].is_alphanumeric() {
            return None;
        }
        let letters = |from: usize| (from..lim).take_while(|&i| chars[i].is_ascii_alphabetic()).count();
        let lower = |a: usize, b: usize| -> String { chars[a..b].iter().map(|c| c.to_ascii_lowercase()).collect() };
        let mid = s + letters(s);
        // A name written in English: Tanaka-san.
        let name = mid < lim && chars[mid] == '-' && chars[s].is_ascii_uppercase();
        if mid == s || mid >= lim || !(name || chars[mid] == '\'') {
            return None;
        }
        let e = mid + 1 + letters(mid + 1);
        if e < lim && chars[e].is_alphanumeric() {
            return None;
        }
        let stem = lower(s, mid);
        let ok = name && matches!(lower(mid + 1, e).as_str(), "san" | "sama" | "kun" | "chan") || !name && match lower(mid + 1, e).as_str() {
            "t" => stem.ends_with('n'),
            "re" | "ve" | "ll" | "m" | "d" | "s" => self.dict.english.contains_key(stem.as_str()) || !self.is_romaji(&stem),
            "clock" => stem == "o",
            _ => false,
        };
        ok.then_some(e)
    }

    pub(super) fn en_is_short(&self, nd: &Node, chars: &[char], sp: &[bool]) -> bool {
        if nd.kind != Kind::En || nd.e - nd.s > 2 || !matches!(nd.out, Out::Span) {
            return false;
        }
        if self.isolated(chars, nd.s as usize, nd.e as usize, sp) {
            return false;
        }
        let w = &chars[nd.s as usize..nd.e as usize];
        self.en.params.short_words.iter().any(|x| x.len() == w.len() && x.chars().zip(w).all(|(a, b)| a == b.to_ascii_lowercase()))
    }

    /// Keep only the short English words that read as romaji: the others
    /// are plain English words already and must not pay the tail penalty.
    pub fn set_short_en_words(&mut self, words: &[&str]) {
        let keep: Vec<String> = words.iter().map(|w| w.to_ascii_lowercase()).filter(|w| self.is_romaji(w)).collect();
        self.en.params.short_words = keep;
    }

    /// Whether input chars [a, b) are all letters and spell a known English
    /// word of at least 3 letters.
    pub(super) fn en_forms_word(&self, chars: &[char], a: usize, b: usize) -> bool {
        if b < a + 3 || b - a > self.en.params.max_len || !chars[a..b].iter().all(|c| c.is_ascii_alphabetic()) {
            return false;
        }
        let w: String = chars[a..b].iter().map(|c| c.to_ascii_lowercase()).collect();
        self.dict.english.contains_key(w.as_str())
    }

    /// English nodes starting at `s`: known English words, unknown ASCII
    /// words that can't be romaji, and capitalised literals (step 3).
    pub(super) fn en_nodes(&self, scan: &Scan, s: usize, lim: usize, nodes: &mut Vec<Node>, starts: &mut Vec<u32>, lower: &mut String) {
        let p = &self.en.params;
        let (chars, upper, reach, w, sp) = (scan.chars, scan.upper, scan.reach, scan.w, scan.sp);
        let c0 = chars[s];
        let mut push = |nodes: &mut Vec<Node>, nd: Node| {
            starts.push(nodes.len() as u32);
            nodes.push(nd);
        };

        // 3. English words, unknown ASCII words, uppercase literals.
        if c0.is_ascii_alphabetic() {
            if let Some(e) = self.contraction_end(chars, sp, s, lim) {
                push(
                    nodes,
                    Node { s: s as u16, e: e as u16, lid: POS_NOUN, rid: POS_NOUN, cost: p.base, kind: Kind::En, out: Out::Span },
                );
            }
            lower.clear();
            let max_e = lim.min(s + p.max_len);
            // An unknown ASCII run must not swallow a known word ("bugwofix").
            let known_at_s = {
                let mut l = String::new();
                let mut found = false;
                for &ch in chars[s..max_e].iter() {
                    if !ch.is_ascii_alphabetic() {
                        break;
                    }
                    l.push(ch.to_ascii_lowercase());
                    if l.len() >= 3 && self.dict.english.contains_key(l.as_str()) {
                        found = true;
                        break;
                    }
                }
                found
            };
            let mut e = s;
            while e < max_e && chars[e].is_ascii_alphabetic() {
                lower.push(chars[e].to_ascii_lowercase());
                e += 1;
                let len = e - s;
                let has_up = upper[e] > upper[s];
                let parsable = reach[s * w + e];
                let mut add = |nodes: &mut Vec<Node>, cost: i32| {
                    push(
                        nodes,
                        Node { s: s as u16, e: e as u16, lid: POS_NOUN, rid: POS_NOUN, cost, kind: Kind::En, out: Out::Span },
                    );
                    push(
                        nodes,
                        Node {
                            s: s as u16,
                            e: e as u16,
                            lid: POS_SAHEN,
                            rid: POS_SAHEN,
                            cost: cost + p.sahen_extra,
                            kind: Kind::En,
                            out: Out::Span,
                        },
                    );
                };
                let known = self.dict.english.get(lower.as_str()).copied();
                if len == 1 && known.is_none() {
                    continue;
                }
                // A known English word filling a whole space-delimited token.
                let tok = if known.is_some_and(|r| r < p.token_max_rank) && self.isolated(chars, s, e, sp) {
                    if (len >= 4 && self.last_after_english(chars, sp, s, e)) || (lower == "no" && Self::before_to_the(chars, sp, e)) {
                        p.token_bonus + 2 * p.between_bonus
                    } else if (lower == "to" && Self::before_determiner(chars, sp, e)) || (len == 2 && self.undecided(chars, sp, s, e)) {
                        p.token_bonus + p.token_bonus_particle
                    } else if len <= 2 && p.short_iso_only.contains(lower) {
                        p.token_bonus_particle
                    } else if len >= 4 && self.between_english(chars, sp, s, e) {
                        p.token_bonus + p.between_bonus
                    } else {
                        p.token_bonus
                    }
                } else {
                    0
                };
                let mut short = len <= 2 && known.is_some() && p.short_words.contains(lower);
                let iso_only = short
                    && !has_up
                    && !(p.particle_unspaced && self.en.lm.is_some())
                    && p.short_iso_only.contains(lower)
                    && !self.isolated(chars, s, e, sp);
                if iso_only {
                    short = false;
                }
                if has_up && len == 1 {
                    // A lone capital is English only if it is a short word ("I").
                    if short {
                        add(nodes, self.en_cost(known.unwrap()) + p.short_extra - tok);
                    }
                } else if has_up {
                    // Capitalised spans (API, GitHub, iPhone) stay literal. Cost grows
                    // with the lowercase tail after the last capital, so "APIno"
                    // splits into "API" + の.
                    let last_up = (s..e).rev().find(|&i| chars[i].is_ascii_uppercase()).unwrap_or(s);
                    let tail = (e - 1 - last_up) as i32;
                    let mut cost = p.upper_base + tail * p.upper_lower_char;
                    if let Some(rank) = known {
                        cost = cost.min(self.en_cost(rank));
                    }
                    if len >= 2 {
                        add(nodes, cost - tok);
                    }
                } else if let Some(rank) = known {
                    if len < 3 && parsable && short {
                        // Short function word: competes with Japanese; the
                        // tail penalty in the search keeps it English only
                        // before more English.
                        add(nodes, self.en_cost(rank) + p.short_extra - tok);
                    } else if len >= 3 || !parsable {
                        // Words that also read as romaji pay a penalty that shrinks
                        // with length: long coincidences are rarer.
                        let pen = if parsable {
                            (p.parsable_penalty - 300 * (len as i32 - 3)).max(0)
                        } else {
                            0
                        };
                        add(nodes, self.en_cost(rank) + pen - tok);
                    }
                } else if !parsable && len >= 3 {
                    if Self::whole_token(chars, sp, s, e) {
                        add(nodes, p.unk_token_base + len as i32 * p.unk_token_char);
                    } else if !known_at_s {
                        add(nodes, p.unk_base + len as i32 * p.unk_char);
                    }
                }
            }
        }
    }
}
