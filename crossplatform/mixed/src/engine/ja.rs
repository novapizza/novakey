//! Japanese: romaji to dictionary words, kana fallback, and the rules that
//! only make sense for Japanese (small-tsu checks, 。、 punctuation).

use super::*;

impl Engine {
    /// Attach a word-pair model and precompute per-entry penalties.
    /// `uni_k`: cost per ln-ratio between a word's corpus count and the most
    /// frequent word with the same reading (capped at `uni_cap`).
    pub fn set_lm(&mut self, lm: Option<Lm>, uni_k: f32, uni_cap: i32, ascii_pen: i32, phrase_pen: i32) {
        let d = &self.dict;
        let mut pen = vec![0i16; d.entries.len()];
        for (i, e) in d.entries.iter().enumerate() {
            let s = d.surface(e);
            if !s.is_empty() && s.is_ascii() {
                pen[i] = ascii_pen.min(i16::MAX as i32) as i16;
            }
            if !crate::erasable(s) {
                pen[i] = i16::MAX;
            }
        }
        if let Some(lm) = &lm {
            let min = self.lm_params.min_count;
            // Entries starting with っ (っし) mostly win when "ss" after an
            // English word is misread as っ. Common ones are real particles
            // (って, っと, っぽい), so only those rare in everyday text pay.
            for (i, e) in d.entries.iter().enumerate() {
                let s = d.surface(e);
                if (s.starts_with('っ') || s.starts_with('ッ')) && lm.uni.get(e.sid as usize).copied().unwrap_or(0) < 20 {
                    pen[i] = (pen[i] as i32 + self.params.ja.sokuon_penalty).min(i16::MAX as i32) as i16;
                }
            }
            // Long all-hiragana entries (よろしくおねがいします) are whole-phrase
            // fallbacks. If everyday text never writes them that way, prefer
            // building the phrase from words.
            for (i, e) in d.entries.iter().enumerate() {
                let s = d.surface(e);
                if s.chars().count() >= 5
                    && s.chars().all(crate::romaji::is_hiragana)
                    && lm.uni.get(e.sid as usize).copied().unwrap_or(0) < min
                {
                    pen[i] = (pen[i] as i32 + phrase_pen).min(i16::MAX as i32) as i16;
                }
            }
            for node in 0..d.node_count() as u32 {
                let (a, b) = d.entry_index_range(node);
                if b - a < 2 {
                    continue;
                }
                let count = |i: u32| lm.uni.get(d.entries[i as usize].sid as usize).copied().unwrap_or(0);
                let cmax = (a..b).map(count).max().unwrap_or(0);
                if cmax < min {
                    continue;
                }
                for i in a..b {
                    let p = (uni_k * ((cmax as f32 + 1.0) / (count(i) as f32 + 1.0)).ln()) as i32;
                    let v = pen[i as usize] as i32 + p.min(uni_cap);
                    pen[i as usize] = v.min(i16::MAX as i32) as i16;
                }
            }
        }
        self.entry_pen = pen;
        self.lm = lm;
    }

    #[inline]
    pub(super) fn walk(&self, node: u32, k: Kana) -> Option<u32> {
        match k {
            Kana::S(s) => {
                let mut nd = node;
                for c in s.chars() {
                    nd = self.dict.child(nd, self.dict.code(c))?;
                }
                Some(nd)
            }
            Kana::C(c) => self.dict.child(node, self.dict.code(c)),
        }
    }

    pub(super) fn ends_sokuon(&self, nd: &Node) -> bool {
        match nd.out {
            Out::KanaChar(c) => c == 'っ',
            _ => self.surface_of(nd).is_some_and(|t| t.ends_with('っ') || t.ends_with('ッ')),
        }
    }

    pub(super) fn starts_s_row(&self, nd: &Node) -> bool {
        let first = match nd.out {
            Out::KanaChar(c) => Some(c),
            _ => self.surface_of(nd).and_then(|t| t.chars().next()),
        };
        matches!(first, Some('さ' | 'し' | 'す' | 'せ' | 'そ' | 'サ' | 'シ' | 'ス' | 'セ' | 'ソ'))
    }

    /// Whether `word` can be read entirely as romaji (with this engine's
    /// mixed-mode romaji rules), i.e. whether it could also be Japanese.
    pub fn is_romaji(&self, word: &str) -> bool {
        let chars: Vec<char> = word.chars().collect();
        let n = chars.len();
        if n == 0 {
            return false;
        }
        let mut ok = vec![false; n + 1];
        ok[0] = true;
        let mut steps = Vec::new();
        for s in 0..n {
            if !ok[s] {
                continue;
            }
            self.romaji.steps(&chars, s, n, &mut steps);
            for &(len, _) in &steps {
                ok[s + len] = true;
            }
        }
        ok[n]
    }

    /// In spaced romaji a verb stem can end in the first t of っ (mot te,
    /// dat ta). Look across the boundary but consume only the stem's t.
    pub(super) fn ja_steps(&self, chars: &[char], sp: &[bool], pos: usize, lim: usize, steps: &mut Vec<(usize, Kana)>) {
        self.romaji.steps(chars, pos, lim, steps);
        if self.word_lang == WordLang::Vietnamese
            && pos + 1 == lim
            && chars[pos] == 't'
            && matches!(chars.get(lim..lim + 2), Some(['t', 'a' | 'e' | 'o']))
            && !sp[lim + 1]
        {
            steps.push((1, Kana::S("っ")));
        }
    }

    /// Japanese nodes starting at `s`: dictionary words reachable through
    /// romaji (step 1), and a hiragana fallback for one romaji step (step 2).
    pub(super) fn ja_nodes(&self, scan: &Scan, s: usize, lim: usize, nodes: &mut Vec<Node>, starts: &mut Vec<u32>, scratch: &mut Scratch) {
        let p = &self.params;
        let (chars, upper) = (scan.chars, scan.upper);
        let Scratch { stack, visited, steps, .. } = scratch;
        let mut push = |nodes: &mut Vec<Node>, nd: Node| {
            starts.push(nodes.len() as u32);
            nodes.push(nd);
        };

        // 1. Japanese dictionary words reachable through romaji.
        stack.clear();
        visited.clear();
        stack.push((s, 0));
        // Accept phonetic greetings only as whole words. A general n -> nn
        // or wa -> ha rule would change unrelated words such as kani and kawa.
        let alias = if self.word_lang == WordLang::Vietnamese
            && (s == 0 || scan.sp[s] || chars[s - 1].is_ascii_punctuation())
            && matches!(chars[s].to_ascii_lowercase(), 'k' | 'w')
        {
            let word: String = chars[s..lim].iter().take_while(|c| c.is_ascii_alphanumeric()).map(char::to_ascii_lowercase).collect();
            let reading = match word.as_str() {
                "wa" if scan.sp[s] => Some("は"),
                "konichiwa" | "konnichiwa" | "konichiha" => Some("こんにちは"),
                "konbanwa" => Some("こんばんは"),
                _ => None,
            };
            reading.and_then(|r| self.walk(0, Kana::S(r)).map(|node| (node, r, s + word.len())))
        } else {
            None
        };
        if let Some((node, _, end)) = alias {
            stack.push((end, node));
        }
        while let Some((pos, node)) = stack.pop() {
            if pos > s {
                let (a, b) = self.dict.entry_index_range(node);
                if a < b {
                    let pen = if upper[pos] > upper[s] { p.ja.upper_penalty } else { 0 };
                    let b = b.min(a + p.ja.max_per_reading as u32);
                    for ei in a..b {
                        let en = &self.dict.entries[ei as usize];
                        if alias.is_some_and(|(id, text, _)| node == id && self.dict.surface(en) != text) {
                            continue;
                        }
                        push(
                            nodes,
                            Node {
                                s: s as u16,
                                e: pos as u16,
                                lid: en.lid,
                                rid: en.rid,
                                cost: en.cost as i32 + pen + self.entry_pen.get(ei as usize).copied().unwrap_or(0) as i32,
                                kind: Kind::Ja,
                                out: Out::Entry(ei, node),
                            },
                        );
                    }
                }
            }
            if pos >= lim || alias.is_some_and(|(id, ..)| node == id) {
                continue;
            }
            self.ja_steps(chars, scan.sp, pos, lim, steps);
            for &(len, k) in steps.iter() {
                if let Some(nd) = self.walk(node, k) {
                    let st = (pos + len, nd);
                    if !visited.contains(&st) {
                        visited.push(st);
                        stack.push(st);
                    }
                }
            }
        }

        // 2. Hiragana fallback for a single romaji step.
        self.ja_steps(chars, scan.sp, s, lim, steps);
        for &(len, k) in steps.iter() {
            let pen = if upper[s + len] > upper[s] { p.ja.upper_penalty } else { 0 };
            push(
                nodes,
                Node {
                    s: s as u16,
                    e: (s + len) as u16,
                    lid: POS_NOUN,
                    rid: POS_NOUN,
                    cost: p.ja.kana_fallback + pen,
                    kind: Kind::Kana,
                    out: match k {
                        Kana::S(x) => Out::Kana(x),
                        Kana::C(c) => Out::KanaChar(c),
                    },
                },
            );
        }
    }

    /// Japanese punctuation for a typed `. , ? !` (render turns it back into
    /// ASCII outside Japanese sentences).
    pub(super) fn ja_symbol(c: char) -> Option<(&'static str, u16)> {
        match c {
            '.' => Some(("。", POS_KUTEN)),
            ',' => Some(("、", POS_TOUTEN)),
            '?' => Some(("？", POS_SYM)),
            '!' => Some(("！", POS_SYM)),
            _ => None,
        }
    }
}
