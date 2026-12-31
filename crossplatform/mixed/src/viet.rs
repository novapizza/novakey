//! Vietnamese syllables: spelling rules and reading typed keys.
//!
//! A Vietnamese typist presses one of three kinds of keys for a syllable,
//! and mixes them freely:
//! - Telex: `aa` â, `aw` ă, `ee` ê, `oo` ô, `ow` ơ, `uw` ư, `dd` đ,
//!   tone keys `s` sắc, `f` huyền, `r` hỏi, `x` ngã, `j` nặng. The tone key and
//!   `w` may come anywhere after the vowel (`tieengs`, `tiesng`, `nguoiwf`).
//! - VNI: digits after the letters, `1`–`5` tones, `6` circumflex, `7` horn,
//!   `8` breve, `9` đ.
//! - No marks at all (`toi di hop`), common in chat.
//!
//! [`decode`] reads one space-separated token as one syllable. Marked input
//! must spell a valid syllable; unmarked input must spell a valid syllable
//! with its marks removed, and is output as typed (restoring the marks is a
//! different problem).

use std::collections::HashSet;
use std::sync::OnceLock;

const ONSETS: &[&str] = &[
    "", "b", "c", "ch", "d", "đ", "g", "gh", "gi", "h", "k", "kh", "l", "m", "n", "ng", "ngh", "nh", "p", "ph", "qu", "r", "s", "t",
    "th", "tr", "v", "x",
];

const RHYMES: &str = "
a ac ach ai am an ang anh ao ap at au ay
ăc ăm ăn ăng ăp ăt
âc âm ân âng âp ât âu ây
e ec em en eng eo ep et
ê êch êm ên ênh êp êt êu
i ia ich im in inh ip it iu iêc iêm iên iêng iêp iêt iêu
y yêm yên yêng yêt yêu
o oa oac oach oai oam oan oang oanh oao oap oat oay oc oe oen oeo oet oi om on ong
ooc oong op ot oăc oăm oăn oăng oăt
ô ôc ôi ôm ôn ông ôp ôt
ơ ơi ơm ơn ơp ơt
u ua uân uâng uât uây uc ui um un ung up ut uê uêch uênh uơ uy uya uych uyên uyêt
uynh uyt uyu uôc uôi uôm uôn uông uôt
ư ưa ưc ưi ưm ưn ưng ưt ưu ươc ươi ươm ươn ương ươp ươt ươu
";

/// Rhymes written after qu that the general rules below refuse: quyên, quyết,
/// quỳnh, quýt, quých, quốc (the u belongs to the onset).
const QU_RHYMES: &str = "yên yêt ynh yt ych ôc";

const VOWELS: &str = "aăâeêioôơuưy";

/// Tones, in Telex key order: none, sắc (s), huyền (f), hỏi (r), ngã (x), nặng (j).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    None,
    Sac,
    Huyen,
    Hoi,
    Nga,
    Nang,
}

impl Tone {
    fn combining(self) -> Option<char> {
        match self {
            Tone::None => None,
            Tone::Sac => Some('\u{0301}'),
            Tone::Huyen => Some('\u{0300}'),
            Tone::Hoi => Some('\u{0309}'),
            Tone::Nga => Some('\u{0303}'),
            Tone::Nang => Some('\u{0323}'),
        }
    }
}

struct Rules {
    /// Valid syllables without tone, with vowel marks (tiêng, đươc).
    bases: HashSet<String>,
    /// The same with every mark removed (tieng, duoc): what unmarked typing gives.
    plain: HashSet<String>,
}

fn valid_parts(onset: &str, rhyme: &str) -> bool {
    let first = rhyme.chars().next().unwrap();
    let front = matches!(first, 'i' | 'e' | 'ê' | 'y');
    if matches!(onset, "k" | "gh" | "ngh") && !front {
        return false;
    }
    if matches!(onset, "c" | "g" | "ng") && front {
        return false;
    }
    if onset == "qu" && matches!(first, 'u' | 'ư' | 'o' | 'ô') {
        return false;
    }
    if onset == "gi" && first == 'y' {
        return false;
    }
    // yên / yêu only without an onset (after one they are written iên / iêu).
    if first == 'y' && rhyme.chars().count() > 1 && !onset.is_empty() {
        return false;
    }
    // iê at the start of a word is written yê.
    if rhyme.starts_with("iê") && onset.is_empty() {
        return false;
    }
    true
}

fn spell(onset: &str, rhyme: &str) -> String {
    // gi + in -> gin, gi + iêng -> giêng, gi + i -> gi
    if onset == "gi" && rhyme.starts_with('i') {
        format!("g{rhyme}")
    } else {
        format!("{onset}{rhyme}")
    }
}

fn rules() -> &'static Rules {
    static R: OnceLock<Rules> = OnceLock::new();
    R.get_or_init(|| {
        let mut bases = HashSet::new();
        for o in ONSETS {
            for r in RHYMES.split_whitespace() {
                if valid_parts(o, r) {
                    bases.insert(spell(o, r));
                }
            }
        }
        bases.extend(QU_RHYMES.split_whitespace().map(|r| format!("qu{r}")));
        let plain = bases.iter().map(|b| strip(b)).collect();
        Rules { bases, plain }
    })
}

/// Remove every mark: tone, circumflex, breve, horn, and đ -> d.
pub fn strip(s: &str) -> String {
    s.chars().filter_map(strip_char).collect()
}

fn strip_char(c: char) -> Option<char> {
    let base = match c {
        'đ' => 'd',
        'Đ' => 'D',
        _ => {
            // Decompose and keep the base letter.
            let mut it = decompose(c);
            it.next().unwrap_or(c)
        }
    };
    Some(base)
}

/// Base letter of a precomposed Vietnamese letter (enough for this alphabet).
fn decompose(c: char) -> impl Iterator<Item = char> {
    const MAP: &[(&str, char)] = &[
        ("àáảãạăằắẳẵặâầấẩẫậ", 'a'),
        ("ÀÁẢÃẠĂẰẮẲẴẶÂẦẤẨẪẬ", 'A'),
        ("èéẻẽẹêềếểễệ", 'e'),
        ("ÈÉẺẼẸÊỀẾỂỄỆ", 'E'),
        ("ìíỉĩị", 'i'),
        ("ÌÍỈĨỊ", 'I'),
        ("òóỏõọôồốổỗộơờớởỡợ", 'o'),
        ("ÒÓỎÕỌÔỒỐỔỖỘƠỜỚỞỠỢ", 'O'),
        ("ùúủũụưừứửữự", 'u'),
        ("ÙÚỦŨỤƯỪỨỬỮỰ", 'U'),
        ("ỳýỷỹỵ", 'y'),
        ("ỲÝỶỸỴ", 'Y'),
    ];
    let base = MAP.iter().find(|(set, _)| set.contains(c)).map_or(c, |&(_, b)| b);
    std::iter::once(base)
}

/// Split a precomposed syllable into its toneless form (marks kept) and tone.
pub fn split_tone(word: &str) -> (String, Tone) {
    const TONED: &[(&str, &str)] = &[
        ("a", "àáảãạ"),
        ("ă", "ằắẳẵặ"),
        ("â", "ầấẩẫậ"),
        ("e", "èéẻẽẹ"),
        ("ê", "ềếểễệ"),
        ("i", "ìíỉĩị"),
        ("o", "òóỏõọ"),
        ("ô", "ồốổỗộ"),
        ("ơ", "ờớởỡợ"),
        ("u", "ùúủũụ"),
        ("ư", "ừứửữự"),
        ("y", "ỳýỷỹỵ"),
    ];
    let tones = [Tone::Huyen, Tone::Sac, Tone::Hoi, Tone::Nga, Tone::Nang];
    let mut tone = Tone::None;
    let mut out = String::with_capacity(word.len());
    for c in word.chars() {
        let mut pushed = false;
        for (base, set) in TONED {
            if let Some(i) = set.chars().position(|x| x == c) {
                out.push_str(base);
                tone = tones[i];
                pushed = true;
                break;
            }
        }
        if !pushed {
            out.push(c);
        }
    }
    (out, tone)
}

/// Index (in chars) of the letter that carries the tone mark.
fn tone_target(s: &[char]) -> usize {
    let is_v = |c: char| VOWELS.contains(c);
    let mut start = 0;
    if s.starts_with(&['q', 'u']) || (s.starts_with(&['g', 'i']) && s.len() > 2 && is_v(s[2])) {
        start = 2;
    }
    let mut idx: Vec<usize> = (start..s.len()).filter(|&i| is_v(s[i])).collect();
    if idx.is_empty() {
        idx = (0..s.len()).filter(|&i| is_v(s[i])).collect();
    }
    if idx.is_empty() {
        return 0;
    }
    if let Some(&m) = idx.iter().rev().find(|&&i| "ăâêôơư".contains(s[i])) {
        return m; // ươ -> on ơ
    }
    let last = *idx.last().unwrap();
    if last < s.len() - 1 || idx.len() == 1 {
        return last; // a final consonant follows: on the last vowel
    }
    if idx.len() == 3 {
        return idx[1];
    }
    // oa, oe: on the second (hoà, khoẻ), as `novakey-core` places it, so a word
    // looks the same in every pair. Other open pairs: on the first (thủy, mía).
    if s[idx[0]] == 'o' && matches!(s[idx[1]], 'a' | 'e') {
        return idx[1];
    }
    idx[0]
}

/// The same syllable with its tone where `decode` puts it (hòa -> hoà).
pub fn respell(word: &str) -> String {
    let (base, tone) = split_tone(word);
    with_tone(&base, tone)
}

/// Put `tone` on a toneless syllable (lowercase, marks kept).
pub fn with_tone(base: &str, tone: Tone) -> String {
    let Some(mark) = tone.combining() else { return base.to_string() };
    let chars: Vec<char> = base.chars().collect();
    let t = tone_target(&chars);
    let mut out = String::with_capacity(base.len() + 3);
    for (i, &c) in chars.iter().enumerate() {
        if i == t {
            out.push(compose(c, mark));
        } else {
            out.push(c);
        }
    }
    out
}

fn compose(c: char, mark: char) -> char {
    const TONED: &[(char, &str)] = &[
        ('a', "àáảãạ"),
        ('ă', "ằắẳẵặ"),
        ('â', "ầấẩẫậ"),
        ('e', "èéẻẽẹ"),
        ('ê', "ềếểễệ"),
        ('i', "ìíỉĩị"),
        ('o', "òóỏõọ"),
        ('ô', "ồốổỗộ"),
        ('ơ', "ờớởỡợ"),
        ('u', "ùúủũụ"),
        ('ư', "ừứửữự"),
        ('y', "ỳýỷỹỵ"),
    ];
    let i = match mark {
        '\u{0300}' => 0,
        '\u{0301}' => 1,
        '\u{0309}' => 2,
        '\u{0303}' => 3,
        _ => 4,
    };
    TONED.iter().find(|(b, _)| *b == c).and_then(|(_, set)| set.chars().nth(i)).unwrap_or(c)
}

fn ends_in_stop(base: &str) -> bool {
    base.ends_with('c') || base.ends_with("ch") || base.ends_with('p') || base.ends_with('t')
}

/// One typed token read as a Vietnamese syllable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Syllable {
    /// The text to output (marks applied; as typed when nothing was marked).
    pub text: String,
    /// The syllable with every mark removed, lowercase: the key for
    /// frequencies and the word-pair model.
    pub plain: String,
    /// A tone key or a vowel mark was typed: strong evidence for Vietnamese.
    pub marked: bool,
}

fn is_vowel(c: char) -> bool {
    VOWELS.contains(c)
}

fn add_circumflex(c: char) -> Option<char> {
    match c {
        'a' => Some('â'),
        'e' => Some('ê'),
        'o' => Some('ô'),
        _ => None,
    }
}

/// Apply Telex `w` / VNI `7`-`8` to the vowels typed so far: uo -> ươ,
/// ua -> ưa, oa -> oă, else the last of u / o / a. Returns false when there
/// is nothing to mark.
fn add_horn(out: &mut [char], breve_only: bool) -> bool {
    let n = out.len();
    let first_v = out.iter().position(|&c| is_vowel(c));
    let Some(fv) = first_v else { return false };
    if !breve_only {
        for i in fv..n.saturating_sub(1) {
            if out[i] == 'u' && out[i + 1] == 'o' {
                out[i] = 'ư';
                out[i + 1] = 'ơ';
                return true;
            }
            if out[i] == 'ư' && out[i + 1] == 'o' {
                out[i + 1] = 'ơ';
                return true;
            }
        }
        for i in fv..n.saturating_sub(1) {
            if out[i] == 'u' && out[i + 1] == 'a' && !(i >= 1 && out[i - 1] == 'q') {
                out[i] = 'ư';
                return true;
            }
        }
    }
    for i in (fv..n).rev() {
        let m = match out[i] {
            'a' => Some('ă'),
            'o' if !breve_only => Some('ơ'),
            'u' if !breve_only && !(i >= 1 && out[i - 1] == 'q') => Some('ư'),
            _ => None,
        };
        if let Some(m) = m {
            out[i] = m;
            return true;
        }
    }
    false
}

/// Telex shortcut: `w` with no vowel before it is ư (`w` ư, `nhw` như,
/// `wa` ưa). Off for now (2026-12-23): `w` then stays w, so Japanese `wa`
/// stays わ, and ư is typed `uw`. `w` after a vowel (`aw` ă, `ow` ơ,
/// `uw` ư, `uow` ươ) is not affected.
pub const TELEX_W_ALONE: bool = false;

/// Read one token (letters and VNI digits) as one Vietnamese syllable.
/// Returns `None` when it can't be one.
pub fn decode(token: &str) -> Option<Syllable> {
    let first = token.chars().next()?;
    if !first.is_ascii_alphabetic() || !token.chars().all(|c| c.is_ascii_alphanumeric()) || token.len() > 12 {
        return None;
    }
    let lower = token.to_ascii_lowercase();
    let mut out: Vec<char> = Vec::with_capacity(8);
    let mut tone = Tone::None;
    let mut marked = false;
    for k in lower.chars() {
        let has_v = out.iter().any(|&c| is_vowel(c));
        let tone_key = match k {
            's' | '1' => Some(Tone::Sac),
            'f' | '2' => Some(Tone::Huyen),
            'r' | '3' => Some(Tone::Hoi),
            'x' | '4' => Some(Tone::Nga),
            'j' | '5' => Some(Tone::Nang),
            _ => None,
        };
        if let Some(t) = tone_key {
            if has_v {
                if tone != Tone::None {
                    return None; // two tone keys (or a doubled key to undo)
                }
                tone = t;
                marked = true;
                continue;
            }
            if k.is_ascii_digit() {
                return None;
            }
        }
        match k {
            '6' => {
                let i = out.iter().rposition(|&c| add_circumflex(c).is_some())?;
                out[i] = add_circumflex(out[i]).unwrap();
                marked = true;
            }
            '7' => {
                if !add_horn(&mut out, false) {
                    return None;
                }
                marked = true;
            }
            '8' => {
                if !add_horn(&mut out, true) {
                    return None;
                }
                marked = true;
            }
            '9' => {
                if out.first() != Some(&'d') {
                    return None;
                }
                out[0] = 'đ';
                marked = true;
            }
            'w' => {
                if has_v {
                    if !add_horn(&mut out, false) {
                        return None;
                    }
                } else if TELEX_W_ALONE {
                    out.push('ư');
                } else {
                    return None;
                }
                marked = true;
            }
            'd' if out.len() == 1 && out[0] == 'd' => {
                out[0] = 'đ';
                marked = true;
            }
            'a' | 'e' | 'o' if has_v => {
                // A second a / e / o adds the circumflex to the first one when
                // typed right after it or after the final consonant ("tono"
                // -> tôn), not after another vowel (oao, oeo are rhymes).
                let target = out.iter().rposition(|&c| c == k).filter(|&i| out[i + 1..].iter().all(|&c| !is_vowel(c)));
                if let Some(i) = target {
                    out[i] = add_circumflex(k).unwrap();
                    marked = true;
                } else {
                    out.push(k);
                }
            }
            c if c.is_ascii_digit() => return None,
            c => out.push(c),
        }
    }
    let mut base: String = out.iter().collect();
    let r = rules();
    // thuở, huơ: "uow" gives ươ, which needs a final; the rare rhyme uơ fits.
    if marked && !r.bases.contains(&base) && base.contains("ươ") {
        let alt = base.replace("ươ", "uơ");
        if r.bases.contains(&alt) {
            base = alt;
        }
    }
    let plain = strip(&base);
    // Marked input must spell a full syllable: a tone without the vowel mark
    // it needs ("desu" -> déu) is rejected, or common Japanese would collide.
    let ok = if marked { r.bases.contains(&base) } else { r.plain.contains(&base) };
    if !ok {
        return None;
    }
    if tone != Tone::None && ends_in_stop(&base) && !matches!(tone, Tone::Sac | Tone::Nang) {
        return None;
    }
    let mut text = if marked { with_tone(&base, tone) } else { lower.clone() };
    // Keep the typist's capitals: first letter, or all of them.
    let letters: Vec<char> = token.chars().filter(|c| c.is_ascii_alphabetic()).collect();
    if letters.len() > 1 && letters.iter().all(|c| c.is_ascii_uppercase()) {
        text = text.to_uppercase();
    } else if first.is_ascii_uppercase() {
        let mut cs = text.chars();
        if let Some(f) = cs.next() {
            text = f.to_uppercase().chain(cs).collect();
        }
    }
    Some(Syllable { text, plain, marked })
}

/// The Telex options of English + Vietnamese, for Vietnamese + Japanese.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TelexOptions {
    /// "Quick Vietnamese": tw -> tư.
    pub quick: bool,
    /// "Bỏ dấu sau", a part of it: did -> đi.
    pub deferred: bool,
}

/// What English + Vietnamese shows for the letters of one word while they are
/// typed. `None` when there is something else among them.
pub fn in_place(token: &str, options: TelexOptions) -> Option<String> {
    use novakey_core::{EngineResult, KeyClass, TelexEngine};
    if token.is_empty() || token.len() > 12 || !token.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut telex = TelexEngine::new();
    telex.set_quick_vietnamese(options.quick);
    telex.set_deferred_diacritics(options.deferred);
    let mut shown = String::new();
    for c in token.chars() {
        match telex.process_key(KeyClass::Letter(c.to_ascii_lowercase()), c.is_ascii_uppercase(), false, false) {
            EngineResult::Replace { backspaces, text } | EngineResult::Restore { backspaces, text } => {
                (0..backspaces).for_each(|_| {
                    shown.pop();
                });
                shown += &text;
            }
            _ => shown.push(c),
        }
    }
    Some(shown)
}

/// [`decode`], and what English + Vietnamese can type besides: words that need
/// `options`, and a mark taken back by typing its key again (iff -> if).
pub fn read(token: &str, options: TelexOptions) -> Option<Syllable> {
    if let Some(syllable) = decode(token) {
        return Some(syllable);
    }
    if undoes_mark(token, options) {
        let text = in_place(token, options)?;
        return Some(Syllable { plain: strip(&text).to_lowercase(), text, marked: true });
    }
    // A w with no vowel before it stays w at the start of a word: わ is typed wa.
    if !(options.quick || options.deferred) || token.starts_with(['w', 'W']) {
        return None;
    }
    let text = in_place(token, options)?;
    let lower = text.to_lowercase();
    (!text.is_ascii() && is_syllable(&lower)).then(|| Syllable { plain: strip(&lower), text, marked: true })
}

/// Whether the last key only takes back the mark the same key just made.
pub fn undoes_mark(token: &str, options: TelexOptions) -> bool {
    let b = token.as_bytes();
    let n = b.len();
    // Only the keys that make marks: the second u of raishuu is just a letter.
    if n < 3 || !token.is_ascii() || !b"sfrxjaeowd".contains(&b[n - 1].to_ascii_lowercase()) || !b[n - 1].eq_ignore_ascii_case(&b[n - 2]) {
        return false;
    }
    let shown = |keys: &str| in_place(keys, options);
    let (Some(before), Some(after)) = (shown(&token[..n - 1]), shown(token)) else { return false };
    if after == token[..n - 1] {
        return true; // ì -> if, tư -> tw
    }
    // Other marks may stay: đóc -> đocs.
    after != token && !after.starts_with(&before) && strip(&after) == strip(&before) + &token[n - 1..]
}

/// Whether `word` (lowercase, any marks) is a valid Vietnamese syllable.
pub fn is_syllable(word: &str) -> bool {
    let (base, tone) = split_tone(word);
    let r = rules();
    if !r.bases.contains(&base) {
        return false;
    }
    !(tone != Tone::None && ends_in_stop(&base) && !matches!(tone, Tone::Sac | Tone::Nang))
}

/// The keys a Telex typist presses for `word` (tone key last): người -> nguowif.
pub fn to_telex(word: &str) -> String {
    let (base, tone) = split_tone(word);
    let mut out = String::new();
    for c in base.chars() {
        match c {
            'â' => out.push_str("aa"),
            'ă' => out.push_str("aw"),
            'ê' => out.push_str("ee"),
            'ô' => out.push_str("oo"),
            'ơ' => out.push_str("ow"),
            'ư' => out.push_str("uw"),
            'đ' => out.push_str("dd"),
            c => out.push(c),
        }
    }
    // ươ is typed uow (the w marks both letters).
    let out = out.replace("uwow", "uow");
    out + tone_key(tone, "sfrxj")
}

/// The keys a VNI typist presses for `word` (marks after their letter, tone
/// digit last): người -> ngu7o7i2.
pub fn to_vni(word: &str) -> String {
    let (base, tone) = split_tone(word);
    let mut out = String::new();
    for c in base.chars() {
        match c {
            'â' => out.push_str("a6"),
            'ă' => out.push_str("a8"),
            'ê' => out.push_str("e6"),
            'ô' => out.push_str("o6"),
            'ơ' => out.push_str("o7"),
            'ư' => out.push_str("u7"),
            'đ' => out.push_str("d9"),
            c => out.push(c),
        }
    }
    let out = out.replace("u7o7", "uo7");
    out + tone_key(tone, "12345")
}

fn tone_key(tone: Tone, keys: &'static str) -> &'static str {
    let i = match tone {
        Tone::None => return "",
        Tone::Sac => 0,
        Tone::Huyen => 1,
        Tone::Hoi => 2,
        Tone::Nga => 3,
        Tone::Nang => 4,
    };
    &keys[i..i + 1]
}

/// Every valid syllable (lowercase, with tone).
pub fn all_syllables() -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for b in &rules().bases {
        let tones: &[Tone] = if ends_in_stop(b) {
            &[Tone::Sac, Tone::Nang]
        } else {
            &[Tone::None, Tone::Sac, Tone::Huyen, Tone::Hoi, Tone::Nga, Tone::Nang]
        };
        for &t in tones {
            v.push(with_tone(b, t));
        }
    }
    v.sort();
    v
}

/// Words of a sentence: (word as written, ends a clause). Punctuation around
/// a word is dropped; a clause ends at `. , ! ? ; :` and brackets/quotes.
fn words_of(sent: &str) -> Vec<(String, bool, bool)> {
    let mut out = Vec::new();
    for raw in sent.split_whitespace() {
        let core = raw.trim_matches(|c: char| !c.is_alphanumeric());
        let ends = raw.ends_with(['.', ',', '!', '?', ';', ':', ')', '"', '”', '…']);
        let starts = raw.starts_with(['(', '"', '“']);
        out.push((core.to_lowercase(), starts, ends));
    }
    out
}

/// Syllable frequencies and a syllable word-pair model, both keyed on the
/// unmarked spelling (so marked and unmarked typing share statistics).
pub struct Trained {
    /// Unmarked syllables, most frequent first; the index is the model id.
    pub vocab: Vec<(String, u32)>,
    /// Syllables with a mark or tone (old-style tone placement, as `decode`
    /// writes them) and their counts, most frequent first.
    pub marked: Vec<(String, u32)>,
    pub lm: crate::lm::Lm,
    /// Sentences left out of the counts (every `holdout_every`-th line).
    pub holdout: Vec<String>,
}

/// Train on a Tatoeba-style file (`id \t lang \t sentence`, or one sentence
/// per line).
pub fn train(corpus: &str, holdout_every: usize, min_pair: u32) -> Trained {
    use crate::lm::{Lm, NO_SID};
    use std::collections::HashMap;
    let mut sents: Vec<Vec<(Option<String>, bool, bool)>> = Vec::new();
    let mut holdout = Vec::new();
    let mut count: HashMap<String, u32> = HashMap::new();
    let mut marked: HashMap<String, u32> = HashMap::new();
    for (i, line) in corpus.lines().enumerate() {
        let sent = line.rsplit('\t').next().unwrap_or("").trim();
        if sent.is_empty() {
            continue;
        }
        if holdout_every > 0 && i % holdout_every == holdout_every - 1 {
            holdout.push(sent.to_string());
            continue;
        }
        let ws: Vec<(Option<String>, bool, bool)> = words_of(sent)
            .into_iter()
            .map(|(w, st, en)| {
                let p = if is_syllable(&w) { Some(strip(&w)) } else { None };
                if let Some(p) = &p {
                    *count.entry(p.clone()).or_insert(0) += 1;
                    if *p != w {
                        let (base, tone) = split_tone(&w);
                        *marked.entry(with_tone(&base, tone)).or_insert(0) += 1;
                    }
                }
                (p, st, en)
            })
            .collect();
        sents.push(ws);
    }
    let mut vocab: Vec<(String, u32)> = count.into_iter().collect();
    vocab.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let id: HashMap<&str, u32> = vocab.iter().enumerate().map(|(i, (w, _))| (w.as_str(), i as u32)).collect();
    let mut uni = vec![0u32; vocab.len() + 2];
    let mut bi = HashMap::default();
    let mut total = 0u64;
    for ws in &sents {
        let mut prev = NO_SID;
        for (p, starts, ends) in ws {
            if *starts {
                prev = NO_SID;
            }
            let cur = p.as_deref().and_then(|p| id.get(p).copied()).unwrap_or(NO_SID);
            if cur != NO_SID {
                uni[cur as usize] += 1;
                total += 1;
                if prev != NO_SID {
                    *bi.entry(((prev as u64) << 32) | cur as u64).or_insert(0u32) += 1;
                }
            }
            prev = if *ends { NO_SID } else { cur };
        }
    }
    bi.retain(|_, c| *c >= min_pair);
    let lm = Lm { uni, total, bi, skip: HashMap::default(), sentences: sents.len() as u64 };
    let mut marked: Vec<(String, u32)> = marked.into_iter().collect();
    marked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Trained { vocab, marked, lm, holdout }
}

/// How a test sentence is typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Telex,
    Vni,
    /// No marks: keys and expected output are the unmarked spelling.
    Plain,
}

/// Words of `sent` the test sets can't type because the spelling rules refuse
/// them. `type_sentence` drops such a sentence, so a gap in the rules never
/// shows as an error there; `jpk train-vi` prints these words instead.
pub fn refused_words(sent: &str) -> Vec<String> {
    sent.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_ascii() && !is_syllable(&w.to_lowercase()))
        .map(|w| w.to_lowercase())
        .collect()
}

/// Type `sent` in `style`: (keys, expected output). Words that aren't
/// Vietnamese syllables (names, numbers, English) are typed as written.
/// Returns None for sentences with characters the test can't type.
pub fn type_sentence(sent: &str, style: Style) -> Option<(String, String)> {
    let mut keys = String::new();
    let mut want = String::new();
    for (i, raw) in sent.split_whitespace().enumerate() {
        if i > 0 {
            keys.push(' ');
            want.push(' ');
        }
        // leading / trailing punctuation stays as typed
        let start = raw.find(|c: char| c.is_alphanumeric()).unwrap_or(raw.len());
        let end = raw.rfind(|c: char| c.is_alphanumeric()).map_or(start, |e| e + raw[e..].chars().next().unwrap().len_utf8());
        let (pre, core, post) = (&raw[..start], &raw[start..end], &raw[end..]);
        for p in [pre, post] {
            if !p.chars().all(|c| matches!(c, '.' | ',' | '?' | '!')) {
                return None;
            }
        }
        let lower = core.to_lowercase();
        let (k, w) = if is_syllable(&lower) {
            let k = match style {
                Style::Telex => to_telex(&lower),
                Style::Vni => to_vni(&lower),
                Style::Plain => strip(&lower),
            };
            let cap = core.chars().next().is_some_and(|c| c.is_uppercase());
            let fix = |s: String| if cap { s.chars().next().map(|f| f.to_uppercase().chain(s.chars().skip(1)).collect()).unwrap_or(s) } else { s };
            let w = if style == Style::Plain { strip(core) } else { core.to_string() };
            (fix(k), w)
        } else if core.is_ascii() {
            (core.to_string(), core.to_string())
        } else {
            return None;
        };
        keys.push_str(pre);
        keys.push_str(&k);
        keys.push_str(post);
        want.push_str(pre);
        want.push_str(&w);
        want.push_str(post);
    }
    Some((keys, want))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Option<String> {
        decode(s).map(|x| x.text)
    }

    #[test]
    fn telex() {
        assert_eq!(d("tooi").as_deref(), Some("tôi"));
        assert_eq!(d("ddi").as_deref(), Some("đi"));
        assert_eq!(d("vieetj").as_deref(), Some("việt"));
        assert_eq!(d("tieengs").as_deref(), Some("tiếng"));
        assert_eq!(d("tieesng").as_deref(), Some("tiếng"));
        assert_eq!(d("nguoiwf").as_deref(), Some("người"));
        assert_eq!(d("nguwowif").as_deref(), Some("người"));
        assert_eq!(d("nguowif").as_deref(), Some("người"));
        assert_eq!(d("masu").as_deref(), Some("máu"));
        assert_eq!(d("cuar").as_deref(), Some("của"));
        assert_eq!(d("cuwar").as_deref(), Some("cửa"));
        assert_eq!(d("hoaf").as_deref(), Some("hoà"));
        assert_eq!(d("khoer").as_deref(), Some("khoẻ"));
        // The lone-w shortcut is off (TELEX_W_ALONE).
        assert_eq!(d("w"), None);
        assert_eq!(d("tw"), None);
        assert_eq!(d("wa"), None);
        assert_eq!(d("tuw").as_deref(), Some("tư"));
        assert_eq!(d("uwa").as_deref(), Some("ưa"));
        assert_eq!(d("quas").as_deref(), Some("quá"));
        assert_eq!(d("quyeets").as_deref(), Some("quyết"));
        assert_eq!(d("quyeenf").as_deref(), Some("quyền"));
        assert_eq!(d("quyeern").as_deref(), Some("quyển"));
        assert_eq!(d("quoocs").as_deref(), Some("quốc"));
        assert_eq!(d("quynhf").as_deref(), Some("quỳnh"));
        assert_eq!(d("quyts").as_deref(), Some("quýt"));
        assert_eq!(d("gif").as_deref(), Some("gì"));
        assert_eq!(d("ddaau").as_deref(), Some("đâu"));
        assert_eq!(d("Tooi").as_deref(), Some("Tôi"));
    }

    #[test]
    fn vni() {
        assert_eq!(d("to6i").as_deref(), Some("tôi"));
        assert_eq!(d("d9i").as_deref(), Some("đi"));
        assert_eq!(d("vie6t5").as_deref(), Some("việt"));
        assert_eq!(d("nguoi72").as_deref(), Some("người"));
    }

    #[test]
    fn unmarked() {
        let s = decode("toi").unwrap();
        assert_eq!((s.text.as_str(), s.marked), ("toi", false));
        assert_eq!(d("nguoi").as_deref(), Some("nguoi"));
        assert_eq!(d("nhanh").as_deref(), Some("nhanh"));
        assert_eq!(decode("tooi").unwrap().plain, "toi");
    }

    #[test]
    fn rejects() {
        for t in ["ka", "ko", "kyou", "desu", "tiesng", "meeting", "shi", "tsu", "nguoiss", "ac2", "hello", "watashi"] {
            assert_eq!(d(t), None, "{t}");
        }
        // stop finals take only sắc / nặng
        assert_eq!(d("macf"), None);
        assert_eq!(d("macs").as_deref(), Some("mác"));
    }

    /// Every syllable typed in Telex or VNI reads back as itself, and its
    /// unmarked spelling reads back as typed.
    #[test]
    fn round_trip_all() {
        let all = all_syllables();
        assert!(all.len() > 10000, "{}", all.len());
        let mut bad = Vec::new();
        for w in &all {
            // oong / ooc (xoong) can't be told from ông / ôc when typed: oo is ô.
            if strip(w).contains("oo") {
                continue;
            }
            for keys in [to_telex(w), to_vni(w)] {
                if decode(&keys).map(|x| x.text).as_deref() != Some(w.as_str()) {
                    bad.push(format!("{w} <- {keys} = {:?}", decode(&keys).map(|x| x.text)));
                }
            }
            let p = strip(w);
            if decode(&p).map(|x| x.text).as_deref() != Some(p.as_str()) {
                bad.push(format!("{w}: unmarked {p}"));
            }
        }
        assert!(bad.is_empty(), "{} failures, e.g. {:?}", bad.len(), &bad[..bad.len().min(20)]);
    }

    #[test]
    fn refused_words_are_reported() {
        assert!(refused_words("Quốc gia quyết định, OK?").is_empty());
        assert_eq!(refused_words("ăn sôcôla"), ["sôcôla"]);
    }

    #[test]
    fn syllables() {
        assert!(is_syllable("người"));
        assert!(is_syllable("tiếng"));
        assert!(!is_syllable("ka"));
        assert_eq!(split_tone("người"), ("ngươi".to_string(), Tone::Huyen));
        assert_eq!(strip("người"), "nguoi");
    }
}
