//! Non-deterministic romaji -> hiragana stepping.
//!
//! Unlike a classic IME, we do not convert romaji to kana up front. The engine
//! asks "which kana can start at input position `pos`?" and explores every
//! answer inside the lattice, so an English word can begin or end at any
//! letter without breaking the Japanese around it.
//!
//! Mixed-mode subset: `l*`, `c*` (except `ch`/`cy`), `q*` and `v*` rules are
//! deliberately left out. Those letters are rare in fast Japanese typing but
//! common in English, so dropping them makes English spans unambiguous.

#[derive(Clone, Copy, Debug)]
pub enum Kana {
    S(&'static str),
    C(char),
}

const TABLE: &str = "
a あ i い u う e え o お
ka か ki き ku く ke け ko こ kya きゃ kyi きぃ kyu きゅ kye きぇ kyo きょ
ga が gi ぎ gu ぐ ge げ go ご gya ぎゃ gyi ぎぃ gyu ぎゅ gye ぎぇ gyo ぎょ
sa さ si し shi し su す se せ so そ sha しゃ shu しゅ she しぇ sho しょ
sya しゃ syu しゅ sye しぇ syo しょ
za ざ zi じ zu ず ze ぜ zo ぞ ja じゃ ji じ ju じゅ je じぇ jo じょ
zya じゃ zyu じゅ zye じぇ zyo じょ jya じゃ jyu じゅ jye じぇ jyo じょ
ta た ti ち chi ち tu つ tsu つ te て to と cha ちゃ chu ちゅ che ちぇ cho ちょ
tya ちゃ tyu ちゅ tye ちぇ tyo ちょ cya ちゃ cyu ちゅ cye ちぇ cyo ちょ
thi てぃ thu てゅ tsa つぁ tsi つぃ tse つぇ tso つぉ twu とぅ
da だ di ぢ du づ de で do ど dya ぢゃ dyu ぢゅ dye ぢぇ dyo ぢょ dhi でぃ dhu でゅ dwu どぅ
na な ni に nu ぬ ne ね no の nya にゃ nyu にゅ nye にぇ nyo にょ nn ん n' ん xn ん
ha は hi ひ hu ふ fu ふ he へ ho ほ hya ひゃ hyu ひゅ hye ひぇ hyo ひょ
fa ふぁ fi ふぃ fe ふぇ fo ふぉ fyu ふゅ
ba ば bi び bu ぶ be べ bo ぼ bya びゃ byu びゅ bye びぇ byo びょ
pa ぱ pi ぴ pu ぷ pe ぺ po ぽ pya ぴゃ pyu ぴゅ pye ぴぇ pyo ぴょ
ma ま mi み mu む me め mo も mya みゃ myu みゅ mye みぇ myo みょ
ya や yu ゆ ye いぇ yo よ
ra ら ri り ru る re れ ro ろ rya りゃ ryu りゅ rye りぇ ryo りょ
wa わ wi うぃ we うぇ wo を wha うぁ
xa ぁ xi ぃ xu ぅ xe ぇ xo ぉ xya ゃ xyu ゅ xyo ょ xtu っ xtsu っ xwa ゎ
- ー
";

pub struct Romaji {
    by_first: Vec<Vec<(&'static [u8], &'static str)>>,
}

impl Default for Romaji {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
pub fn is_hiragana(c: char) -> bool {
    ('\u{3041}'..='\u{3096}').contains(&c)
}

#[inline]
pub fn is_katakana(c: char) -> bool {
    ('\u{30A1}'..='\u{30F6}').contains(&c)
}

#[inline]
pub fn kata_to_hira(c: char) -> char {
    if is_katakana(c) {
        char::from_u32(c as u32 - 0x60).unwrap_or(c)
    } else {
        c
    }
}

pub fn hira_to_kata(s: &str) -> String {
    s.chars()
        .map(|c| {
            if is_hiragana(c) {
                char::from_u32(c as u32 + 0x60).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

impl Romaji {
    pub fn new() -> Self {
        let mut by_first: Vec<Vec<(&'static [u8], &'static str)>> = vec![Vec::new(); 128];
        let toks: Vec<&'static str> = TABLE.split_whitespace().collect();
        for pair in toks.chunks(2) {
            let r = pair[0].as_bytes();
            by_first[r[0] as usize].push((r, pair[1]));
        }
        Romaji { by_first }
    }

    /// Every way to consume input starting at `pos` (not crossing `lim`).
    /// Pushes `(chars_consumed, kana)` into `out` (cleared first).
    pub fn steps(&self, input: &[char], pos: usize, lim: usize, out: &mut Vec<(usize, Kana)>) {
        out.clear();
        let c = input[pos];
        if is_hiragana(c) || c == 'ー' {
            out.push((1, Kana::C(c)));
            return;
        }
        if is_katakana(c) {
            out.push((1, Kana::C(kata_to_hira(c))));
            return;
        }
        if !c.is_ascii() {
            return;
        }
        let lc = c.to_ascii_lowercase();
        for &(r, k) in &self.by_first[lc as usize] {
            if pos + r.len() > lim {
                continue;
            }
            if r
                .iter()
                .enumerate()
                .all(|(i, &b)| input[pos + i].to_ascii_lowercase() == b as char)
            {
                out.push((r.len(), Kana::S(k)));
            }
        }
        let next = if pos + 1 < lim {
            Some(input[pos + 1].to_ascii_lowercase())
        } else {
            None
        };
        if lc == 'n' {
            // Bare n -> ん before a consonant (incl. y/n: lattice resolves
            // "konya" vs "kinyuu"), before a non-letter, or at the end.
            let ok = match next {
                None => true,
                Some(nx) if nx.is_ascii_alphabetic() => !matches!(nx, 'a' | 'i' | 'u' | 'e' | 'o'),
                Some(nx) => nx != '\'',
            };
            if ok {
                out.push((1, Kana::S("ん")));
            }
        } else if matches!(
            lc,
            'b' | 'd' | 'f' | 'g' | 'h' | 'j' | 'k' | 'm' | 'p' | 'r' | 's' | 't' | 'w' | 'y' | 'z'
        ) {
            if let Some(nx) = next {
                if nx == lc || (lc == 't' && nx == 'c') {
                    out.push((1, Kana::S("っ")));
                }
            }
        }
    }
}
