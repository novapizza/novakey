use jpkcore::{builder, ko, Dict, Engine, Lm, UserDict};
use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

const USAGE: &str = "jpk — mixed Japanese/English conversion engine

USAGE:
  jpk en-words [corpus] [out]      English word list (default data/raw/eng_sentences.tsv -> data/en_words.txt)
  jpk build [raw_dir] [out]        build dictionary (default data/raw -> data/jpk.dict)
  jpk train [corpus] [out]         word-pair model (default data/raw/jpn_sentences.tsv -> data/jpk.lm)
  jpk train-vi [corpus] [outdir]   Vietnamese syllables + model (default data/raw/vie_sentences.tsv -> data/vi), test sets in tests/vi
  jpk train-ko [corpus...]         Korean model (default data/raw/kor_sentences.tsv -> data/ko), test set in tests/ko
  jpk eval-ko [-v] <text>...       types Korean + English lines and compares; -v shows the wrong ones
  jpk convert-ko <keys>...         convert keys of the Korean keyboard
  jpk repack                       rewrite dictionary + models in the compact format (checks they load back identical)
  jpk convert <text>...            convert and show segments + candidates
  jpk repl                         interactive; pick candidates to teach it
  jpk learn-test [learning.tsv]    scripted picks + expectations (default tests/learning.tsv)
  jpk eval [tests.tsv]             exact-match accuracy (default tests/mixed.tsv)
  jpk mozc-eval [evaluation.tsv]   accuracy on Mozc's own regression set (kana input)
  jpk bench [tests.tsv]            per-keystroke latency (re-converts every prefix)
  jpk serve [port]                 web demo at http://localhost:8787 (learning in data/demo_user.tsv)
  jpk dict-test [all|en|ja]        dictionary-wide tests: English kept inside Japanese, common Japanese words (reports in data/reports)
  jpk calibrate [files...]         confidence threshold table (default data/holdout.tsv + tests/mixed.tsv)
  jpk explain <input> a=b ...      cost breakdown of a forced segmentation

Dictionary path: $JPK_DICT or data/jpk.dict
User learning:   $JPK_USER or data/user.tsv
Word-pair model: $JPK_LM or data/jpk.lm (set JPK_NO_LM=1 to disable)
Language pair:   English + Japanese; JPK_PAIR=vi for Vietnamese + Japanese, and
                 in eval-ko and convert-ko for Vietnamese + Korean (data/vi)";

fn dict_path() -> PathBuf {
    env::var("JPK_DICT").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("data/jpk.dict"))
}

fn user_path() -> PathBuf {
    env::var("JPK_USER").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("data/user.tsv"))
}

fn load_engine() -> Engine {
    let t = Instant::now();
    let dict = match Dict::load(&dict_path()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("cannot load {}: {e}\nrun `jpk build` first", dict_path().display());
            std::process::exit(1);
        }
    };
    eprintln!("loaded dictionary in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    let mut engine = Engine::new(dict);
    if let Some(v) = env::var("JPK_EN_CTX").ok().and_then(|v| v.parse().ok()) {
        engine.en.params.context_bonus = v;
    }
    if let Some(v) = env::var("JPK_CONF").ok().and_then(|v| v.parse().ok()) {
        engine.confidence_threshold = v;
    }
    if let Some(v) = env::var("JPK_SPLIT_PEN").ok().and_then(|v| v.parse().ok()) {
        engine.en.params.split_penalty = v;
    }
    if let Some(v) = env::var("JPK_SOKUON_PEN").ok().and_then(|v| v.parse().ok()) {
        engine.params.ja.sokuon_penalty = v;
    }
    // Short English function words (a, I, no, to, in...). JPK_SHORT_EN="" turns them off.
    if let Ok(v) = env::var("JPK_SHORT_EN") {
        let words: Vec<&str> = v.split([',', ' ']).filter(|w| !w.is_empty()).collect();
        engine.set_short_en_words(&words);
    }
    if let Some(v) = env::var("JPK_SHORT_PEN").ok().and_then(|v| v.parse().ok()) {
        engine.en.params.short_tail_penalty = v;
    }
    if let Some(v) = env::var("JPK_SHORT_EXTRA").ok().and_then(|v| v.parse().ok()) {
        engine.en.params.short_extra = v;
    }
    // Spaces as an English signal (see EnParams::token_mode).
    if let Some(v) = env::var("JPK_TOKEN_MODE").ok().and_then(|v| v.parse().ok()) {
        engine.en.params.token_mode = v;
    }
    if let Some(v) = env::var("JPK_TOKEN_BONUS").ok().and_then(|v| v.parse().ok()) {
        engine.en.params.token_bonus = v;
    }
    if let Some(v) = env::var("JPK_TOKEN_BONUS_PARTICLE").ok().and_then(|v| v.parse().ok()) {
        engine.en.params.token_bonus_particle = v;
    }
    // English word-pair model (optional file; JPK_NO_ENLM turns it off).
    if env::var("JPK_NO_ENLM").is_err() {
        let ep = env::var("JPK_ENLM").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("data/jpk.enlm"));
        if let Ok(elm) = Lm::load(&ep) {
            if elm.uni.len() == engine.dict.en_words.len() + 2 {
                engine.en.lm = Some(elm);
            } else {
                eprintln!("{} does not match the dictionary's English list; run `jpk train-en`", ep.display());
            }
        }
    }
    let envf32 = |k: &str| env::var(k).ok().and_then(|v| v.parse::<f32>().ok());
    if let Some(v) = envf32("JPK_EN_LO") {
        engine.en.lm_params.lo = v;
    }
    if let Some(v) = envf32("JPK_TOKEN_MAXRANK") {
        engine.en.params.token_max_rank = v as u32;
    }
    if let Some(v) = envf32("JPK_EN_K") {
        engine.en.params.pair_k = v;
    }
    if let Some(v) = envf32("JPK_EN_KP") {
        engine.en.params.pair_k_particle = v;
    }
    if let Some(v) = envf32("JPK_EN_PSTEP") {
        engine.en.params.particle_step = v as i32;
    }
    if let Some(v) = envf32("JPK_EN_UNSPACED") {
        engine.en.params.particle_unspaced = v != 0.0;
    }
    if let Ok(v) = env::var("JPK_SHORT_ISO") {
        engine.en.params.short_iso_only = v.split([',', ' ']).filter(|w| !w.is_empty()).map(|w| w.to_ascii_lowercase()).collect();
    }
    // Language pair: JPK_PAIR=vi makes Vietnamese the word language
    // (data from $JPK_VI_DIR or data/vi, made by `jpk train-vi`).
    if env::var("JPK_PAIR").is_ok_and(|v| v == "vi") {
        let dir = env::var("JPK_VI_DIR").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("data/vi"));
        match jpkcore::Vietnamese::load(&dir) {
            Ok(v) => {
                eprintln!("pair: Vietnamese + Japanese ({} syllables, model {})", v.ids.len(), if v.lm.is_some() { "loaded" } else { "missing" });
                engine.vi = v;
                engine.word_lang = jpkcore::WordLang::Vietnamese;
            }
            Err(e) => {
                eprintln!("cannot load {}: {e}\nrun `jpk train-vi` first", dir.display());
                std::process::exit(1);
            }
        }
        let vp = &mut engine.vi.params;
        let envi = |k: &str| env::var(k).ok().and_then(|v| v.parse::<f32>().ok());
        if let Some(v) = envi("JPK_VI_BASE") { vp.base = v as i32; }
        if let Some(v) = envi("JPK_VI_LOG") { vp.log = v; }
        if let Some(v) = envi("JPK_VI_MARKED") { vp.marked_bonus = v as i32; }
        if let Some(v) = envi("JPK_VI_MARKED_RJ") { vp.marked_romaji_bonus = v as i32; }
        if let Some(v) = envi("JPK_VI_SHARE") { vp.marked_share = v; }
        if let Some(v) = envi("JPK_VI_EN_MIN") { vp.english_min_len = v as usize; }
        if let Some(v) = envi("JPK_VI_EN_BASE") { vp.english_base = v as i32; }
        if let Some(v) = envi("JPK_VI_EN_LOG") { vp.english_log = v; }
        if let Some(v) = envi("JPK_VI_CHAIN") { vp.chain_bonus = v as i32; }
        if let Some(v) = envi("JPK_VI_CTX") { vp.context_bonus = v as i32; }
        if let Some(v) = envi("JPK_VI_ALONE") { vp.alone_bonus = v as i32; }
        if let Some(v) = envi("JPK_VI_PAIRK") { vp.pair_k = v; }
        if let Some(v) = envi("JPK_VI_LIT") { vp.lit_base = v as i32; }
        if let Some(v) = envi("JPK_VI_UNK") { vp.unknown_rank = v as u32; }
    }
    // ASCII-surface penalty applies even without a model.
    engine.set_lm(None, 0.0, 0, 1500, 0);
    if env::var("JPK_NO_LM").is_err() {
        let lp = env::var("JPK_LM").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("data/jpk.lm"));
        match Lm::load(&lp) {
            Ok(lm) => {
                eprintln!("loaded word-pair model ({} pairs) in {:.0} ms total", lm.bi.len(), t.elapsed().as_secs_f64() * 1000.0);
                let envf = |k: &str, d: f32| env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
                engine.lm_params.k = envf("JPK_LM_K", engine.lm_params.k);
                engine.lm_params.k_skip = envf("JPK_SKIP_K", engine.lm_params.k_skip);
                engine.lm_beam = envf("JPK_LM_BEAM", engine.lm_beam as f32) as usize;
                engine.lm_prune = envf("JPK_LM_PRUNE", engine.lm_prune as f32) as i32;
                engine.lm_en_class = env::var("JPK_NO_EN_CLASS").is_err();
                engine.set_lm(
                    Some(lm),
                    envf("JPK_UNI_K", 300.0),
                    envf("JPK_UNI_CAP", 2500.0) as i32,
                    envf("JPK_ASCII_PEN", 1500.0) as i32,
                    envf("JPK_PHRASE_PEN", 2000.0) as i32,
                );
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("ignoring {}: {e}", lp.display()),
        }
    }
    engine
}

/// Engine plus the user's learned entries (for convert / repl).
fn load_engine_with_user() -> Engine {
    let mut e = load_engine();
    match UserDict::load(&user_path()) {
        Ok(u) => {
            if !u.is_empty() {
                eprintln!("loaded {} learned entries from {}", u.len(), user_path().display());
            }
            e.user = u;
        }
        Err(err) => eprintln!("ignoring {}: {err}", user_path().display()),
    }
    e
}

fn load_korean() -> ko::Korean {
    let data = Path::new("data");
    let engine = if env::var("JPK_PAIR").is_ok_and(|v| v == "vi") { ko::Korean::load_with_vietnamese(data, &data.join("vi")) } else { ko::Korean::load(data) };
    engine.unwrap_or_else(|e| {
        eprintln!("cannot load the Korean data: {e}\nrun `jpk train-ko` first");
        std::process::exit(1);
    })
}

/// Type each line of `file` and compare. The file has only the text: Hangul
/// turns back into keys without doubt.
fn eval_ko(engine: &ko::Korean, file: &str, verbose: bool) {
    let text = fs::read_to_string(file).expect("read test");
    let (mut lines, mut good_lines, mut words, mut bad_words, mut unsettled, mut typing, mut flips, mut slowest) = (0, 0, 0, 0, 0, 0, 0, 0.0f64);
    let mut spent = 0.0;
    for want in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let Some(keys) = ko::train::keys_for(want) else {
            eprintln!("cannot be typed: {want}");
            continue;
        };
        // As it is typed: how often three or more characters on the screen change.
        let mut shown = String::new();
        for n in 1..=keys.len() {
            let t = Instant::now();
            let runs = engine.convert(&keys[..n], &[]);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            spent += ms;
            slowest = slowest.max(ms);
            typing += 1;
            let now = ko::line(&keys[..n], &runs);
            let same = shown.chars().zip(now.chars()).take_while(|(a, b)| a == b).count();
            flips += (shown.chars().count() - same >= 3) as usize;
            shown = now;
        }
        lines += 1;
        let at_end = engine.convert_text(&keys);
        let got = engine.convert_text(&format!("{keys} "));
        unsettled += (at_end != want) as usize;
        good_lines += (got.trim_end() == want) as usize;
        let bad = got.split_whitespace().zip(want.split_whitespace()).filter(|(g, w)| g != w).count();
        words += want.split_whitespace().count();
        bad_words += bad;
        if verbose && bad > 0 {
            println!("  want {want}\n  got  {got}");
        }
    }
    println!(
        "{file}: {good_lines}/{lines} lines ({:.1}%), wrong words {bad_words}/{words} ({:.2}%), lines wrong at Enter {unsettled}, rewrites per 100 words {:.1}, key {:.3} ms avg {slowest:.2} max",
        100.0 * good_lines as f64 / lines.max(1) as f64,
        100.0 * bad_words as f64 / words.max(1) as f64,
        100.0 * flips as f64 / words.max(1) as f64,
        spent / typing.max(1) as f64,
    );
}

fn read_tests(path: &Path) -> Vec<(String, String)> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("cannot read {}: {e}", path.display());
        std::process::exit(1);
    });
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut it = l.split('\t');
            Some((it.next()?.to_string(), it.next()?.trim().to_string()))
        })
        .collect()
}

fn show(engine: &Engine, input: &str) {
    let t = Instant::now();
    let conv = engine.convert(input, true);
    let us = t.elapsed().as_secs_f64() * 1e6;
    println!("{}", conv.text);
    let alts = engine.convert_nbest(input, false, 6).alternatives;
    if alts.len() > 1 {
        let list: Vec<String> = alts.iter().skip(1).map(|(t, c)| format!("{t} (+{c})")).collect();
        println!("alternatives: {}", list.join("  "));
    }
    // Review line: unsure segments in ⟨best|runner-up⟩, everything else auto-applied.
    if conv.segments.iter().any(|s| !s.confident) {
        let mut review = String::new();
        let mut prev_en = false;
        let segs = &conv.segments;
        let mut i = 0;
        while i < segs.len() {
            let s = &segs[i];
            let is_en = s.kind == jpkcore::Kind::En;
            if is_en && prev_en {
                review.push(' ');
            }
            prev_en = is_en;
            if s.confident {
                review.push_str(&s.text);
                i += 1;
                continue;
            }
            // Neighbouring unsure segments that lose to the same competitor
            // (e.g. は+知ら vs 走ら) are shown as one choice.
            let mut j = i + 1;
            let mut best = s.text.clone();
            let alt_end = s.runner_up_span.map_or(s.end, |(_, e)| e);
            while j < segs.len() && segs[j].end <= alt_end {
                best.push_str(&segs[j].text);
                j += 1;
            }
            let alt = s
                .runner_up
                .clone()
                .filter(|r| *r != best)
                .or_else(|| s.candidates.iter().find(|c| **c != s.text).cloned());
            match alt {
                Some(a) => review.push_str(&format!("⟨{best}|{a}⟩")),
                None => review.push_str(&format!("⟨{best}⟩")),
            }
            i = j;
        }
        println!("unsure: {review}");
    } else {
        println!("unsure: none (all segments auto-applied)");
    }
    println!("  ({:.0} µs, {} lattice nodes)", us, conv.lattice_nodes);
    for (i, s) in conv.segments.iter().enumerate() {
        let cands: Vec<String> =
            s.candidates.iter().take(8).enumerate().map(|(j, x)| format!("{j}:{x}")).collect();
        let mark = if s.learned { "*" } else if !s.confident { "?" } else { " " };
        let margin = if s.margin == i32::MAX { "   -".to_string() } else { format!("{:>5}", s.margin) };
        let flip = s.flip.as_deref().map(|f| format!("  ⇄ {f}")).unwrap_or_default();
        println!("  {i:>2}{mark}{:<10} {:<4?} {margin} {:<12} {}{flip}", s.key, s.kind, s.text, cands.join("  "));
    }
}

/// Scripted learning check. Lines:
///   pick<TAB>input<TAB>typed span<TAB>surface
///   expect<TAB>input<TAB>expected output
fn learn_test(engine: &mut Engine, path: &Path) {
    let text = fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("cannot read {}: {e}", path.display());
        std::process::exit(1);
    });
    let (mut ok, mut total) = (0, 0);
    for line in text.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
        let f: Vec<&str> = line.split('\t').collect();
        match (f.first().copied(), f.len()) {
            (Some("pick"), 4) => {
                let chars: Vec<char> = f[1].chars().filter(|c| *c != ' ').collect();
                let span: Vec<char> = f[2].chars().collect();
                let lower: Vec<char> = chars.iter().map(|c| c.to_ascii_lowercase()).collect();
                let Some(s) = (0..=lower.len().saturating_sub(span.len())).find(|&i| lower[i..i + span.len()] == span[..]) else {
                    println!("SKIP pick: '{}' not in '{}'", f[2], f[1]);
                    continue;
                };
                let won = engine.learn(f[1], s, s + span.len(), f[3]);
                println!("pick  {} : {} -> {}{}", f[1], f[2], f[3], if won { "" } else { "  (did not win!)" });
            }
            // flip<TAB>input<TAB>typed span: switch that segment to the other
            // language, the way the demo page's flip key does.
            (Some("flip"), 3) => {
                let chars: Vec<char> = f[1].chars().filter(|c| *c != ' ').collect();
                let span: Vec<char> = f[2].chars().collect();
                let lower: Vec<char> = chars.iter().map(|c| c.to_ascii_lowercase()).collect();
                let conv = engine.convert(f[1], true);
                let seg = conv.segments.iter().find(|g| g.end - g.start == span.len() && lower[g.start..g.end] == span[..]);
                match seg.and_then(|g| g.flip.clone().map(|t| (g.start, g.end, g.text.clone(), t))) {
                    Some((s, e, from, to)) => {
                        let won = engine.learn(f[1], s, e, &to);
                        println!("flip  {} : {} -> {}{}", f[1], from, to, if won { "" } else { "  (did not win!)" });
                    }
                    None => println!("SKIP flip: no flippable segment '{}' in '{}'", f[2], f[1]),
                }
            }
            (Some("expect"), 3) => {
                total += 1;
                let got = engine.convert(f[1], false).text;
                if got == f[2] {
                    ok += 1;
                    println!("  ok  {} -> {got}", f[1]);
                } else {
                    println!("  FAIL {}\n       got  {got}\n       want {}", f[1], f[2]);
                }
            }
            _ => println!("bad line: {line}"),
        }
    }
    println!("\n{ok}/{total} expectations met");
}

/// Accepted spelling variants: (variant, canonical), longest variant first.
/// A missing file means no variants.
fn load_variants(path: &Path) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t').map(|(c, x)| (x.trim().to_string(), c.trim().to_string())))
        .filter(|(x, _)| !x.is_empty())
        .collect();
    v.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
    v
}

/// Folds fullwidth ASCII to halfwidth, then rewrites every variant to its
/// canonical form (longest first). Applied to both sides of a comparison.
fn normalize_variants(s: &str, variants: &[(String, String)]) -> String {
    let mut out: String = s
        .chars()
        .map(|c| match c as u32 {
            0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            0x3000 => ' ',
            _ => c,
        })
        .collect();
    for (x, c) in variants {
        if out.contains(x.as_str()) {
            out = out.replace(x.as_str(), c);
        }
    }
    out
}

/// Tiny matcher for Mozc's patterns: optional ^ / $ / leading-trailing .*
/// around a literal. Returns None for patterns it cannot handle.
fn simple_regex(pat: &str, s: &str) -> Option<bool> {
    let mut p = pat;
    let anchored_start = p.starts_with('^');
    p = p.trim_start_matches('^');
    let anchored_end = p.ends_with('$');
    p = p.trim_end_matches('$');
    let lead = p.starts_with(".*");
    let trail = p.ends_with(".*") && p.len() >= 2;
    let lit = p.trim_start_matches(".*").trim_end_matches(".*");
    if lit.chars().any(|c| ".*+?()[]{}|\\^$".contains(c)) {
        return None;
    }
    Some(match (lead || !anchored_start, trail || !anchored_end) {
        (true, true) => s.contains(lit),
        (false, true) => s.starts_with(lit),
        (true, false) => s.ends_with(lit),
        (false, false) => s == lit,
    })
}

/// For each char of `got`, whether it is part of a longest common
/// subsequence with `want` (used to mark segments right or wrong).
fn lcs_matched(got: &[char], want: &[char]) -> Vec<bool> {
    let (n, m) = (got.len(), want.len());
    let mut dp = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if got[i] == want[j] { dp[i + 1][j + 1] + 1 } else { dp[i + 1][j].max(dp[i][j + 1]) };
        }
    }
    let mut out = vec![false; n];
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if got[i] == want[j] {
            out[i] = true;
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

fn main() {
    let args: Vec<String> = env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("train-ko") => {
            // Leaves out every 20th sentence, as a test.
            let default = ["data/raw/kor_sentences.tsv".to_string()];
            let files = if args.len() > 2 { &args[2..] } else { &default };
            let text: String = files.iter().map(|f| fs::read_to_string(f).expect("read corpus") + "\n").collect();
            let mut seen = std::collections::HashSet::new();
            let letters = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
            let sentences: Vec<&str> = text.lines().filter_map(|l| l.rsplit('\t').next()).map(str::trim).filter(|s| !s.is_empty() && seen.insert(letters(s))).collect();
            let held = |i: usize| i % 20 == 0;
            let lm = ko::train::train(sentences.iter().enumerate().filter(|(i, _)| !held(*i)).map(|(_, s)| *s), &fs::read_to_string("data/ko/ko_extra.txt").expect("read ko_extra.txt"));
            let mut test = String::from("# Left out of the Korean model. From the Tatoeba project (CC BY 2.0 FR) and\n# Mozilla Common Voice (CC0). Generated by `jpk train-ko`.\n");
            for s in sentences.iter().enumerate().filter(|(i, s)| held(*i) && ko::train::keys_for(s).is_some()).map(|(_, s)| s) {
                test += &format!("{s}\n");
            }
            fs::write("tests/ko/holdout.txt", test).expect("write test");
            lm.save(Path::new("data/ko/ko.lm")).expect("write model");
            println!("{} sentences, {} pairs, {} triples", lm.sentences, lm.bi.len(), lm.skip.len());
        }
        Some("eval-ko") => {
            let engine = load_korean();
            let files: Vec<&String> = args[2..].iter().filter(|a| *a != "-v").collect();
            for file in files {
                eval_ko(&engine, file, args.iter().any(|a| a == "-v"));
            }
        }
        Some("convert-ko") => {
            let engine = load_korean();
            for keys in &args[2..] {
                let readings: Vec<String> = engine.convert(keys, &[]).iter().map(|r| format!("{:?}", r.reading)).collect();
                println!("{}    {}", engine.convert_text(keys), readings.join(" "));
            }
        }
        Some("en-words") => {
            let corpus = PathBuf::from(args.get(2).map(String::as_str).unwrap_or("data/raw/eng_sentences.tsv"));
            let out = PathBuf::from(args.get(3).map(String::as_str).unwrap_or("data/en_words.txt"));
            let text = fs::read_to_string(&corpus).unwrap_or_else(|e| {
                eprintln!("cannot read {}: {e}", corpus.display());
                std::process::exit(1);
            });
            let words = builder::english_words(&text);
            let mut list = String::from(
                "# English words and how often they occur in the sentences of the Tatoeba project,\n\
                 # https://tatoeba.org, licensed under CC BY 2.0 FR. Generated by `jpk en-words`.\n",
            );
            for (word, count) in &words {
                list += &format!("{word} {count}\n");
            }
            fs::write(&out, list).expect("write word list");
            println!("{}: {} words", out.display(), words.len());
        }
        Some("build") => {
            let raw = PathBuf::from(args.get(2).map(String::as_str).unwrap_or("data/raw"));
            let out = PathBuf::from(args.get(3).map(String::as_str).unwrap_or("data/jpk.dict"));
            let english = raw.parent().map(|p| p.join("en_words.txt")).unwrap_or_default();
            let extra = raw.parent().map(|p| p.join("en_extra.txt"));
            let block = raw.parent().map(|p| p.join("en_block.txt"));
            let t = Instant::now();
            let dict = builder::build(&raw, &english, extra.as_deref(), block.as_deref()).unwrap_or_else(|e| {
                eprintln!("build failed: {e}");
                std::process::exit(1);
            });
            dict.save(&out).expect("write dictionary");
            let size = fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
            println!(
                "built {} in {:.1}s: {} trie nodes, {} entries, {} English words, {:.1} MB",
                out.display(),
                t.elapsed().as_secs_f64(),
                dict.node_count(),
                dict.entries.len(),
                dict.en_words.len(),
                size as f64 / 1e6
            );
        }
        Some("repack") => {
            // Rewrite dictionary and models in the compact format, then load
            // them back and check that nothing changed.
            let fail = |what: &str| -> ! {
                eprintln!("repack: {what}");
                std::process::exit(1);
            };
            let mb = |b: usize| b as f64 / 1e6;
            let dp = dict_path();
            let old = fs::metadata(&dp).map(|m| m.len() as usize).unwrap_or(0);
            let dict = Dict::load(&dp).unwrap_or_else(|e| fail(&format!("cannot load {}: {e}", dp.display())));
            let (bytes, sizes) = dict.encode();
            let back = Dict::load_bytes(&bytes).unwrap_or_else(|e| fail(&format!("re-read failed: {e}")));
            let same = back.alphabet == dict.alphabet
                && back.first_child == dict.first_child
                && back.n_child == dict.n_child
                && back.label == dict.label
                && back.parent == dict.parent
                && back.entry_start == dict.entry_start
                && back.entries == dict.entries
                && back.surfaces == dict.surfaces
                && back.n_surfaces == dict.n_surfaces
                && back.conn_n == dict.conn_n
                && back.conn == dict.conn
                && back.en_words == dict.en_words;
            if !same {
                fail("dictionary does not round-trip; nothing written");
            }
            fs::write(&dp, &bytes).expect("write dictionary");
            println!("{}: {:.1} MB -> {:.1} MB (identical after reload)", dp.display(), mb(old), mb(bytes.len()));
            for (name, n) in sizes {
                println!("  {name:<11} {:6.2} MB", mb(n));
            }
            let lm_paths = [
                env::var("JPK_LM").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("data/jpk.lm")),
                env::var("JPK_ENLM").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("data/jpk.enlm")),
            ];
            for lp in lm_paths {
                if !lp.exists() {
                    continue;
                }
                let old = fs::metadata(&lp).map(|m| m.len() as usize).unwrap_or(0);
                let lm = Lm::load(&lp).unwrap_or_else(|e| fail(&format!("cannot load {}: {e}", lp.display())));
                let bytes = lm.encode();
                let back = Lm::load_bytes(&bytes).unwrap_or_else(|e| fail(&format!("re-read failed: {e}")));
                if back.uni != lm.uni
                    || back.total != lm.total
                    || back.sentences != lm.sentences
                    || back.bi != lm.bi
                    || back.skip != lm.skip
                {
                    fail(&format!("{} does not round-trip; not written", lp.display()));
                }
                fs::write(&lp, &bytes).expect("write model");
                println!("{}: {:.1} MB -> {:.1} MB (identical after reload)", lp.display(), mb(old), mb(bytes.len()));
            }
        }
        Some("train-vi") => {
            // Vietnamese syllable frequencies + word-pair model, and held-out
            // sentences typed three ways as test sets.
            let corpus = PathBuf::from(args.get(2).map(String::as_str).unwrap_or("data/raw/vie_sentences.tsv"));
            let out = PathBuf::from(args.get(3).map(String::as_str).unwrap_or("data/vi"));
            let text = fs::read_to_string(&corpus).unwrap_or_else(|e| {
                eprintln!("cannot read {}: {e}", corpus.display());
                std::process::exit(1);
            });
            let t = Instant::now();
            let tr = jpkcore::viet::train(&text, 10, 2);
            fs::create_dir_all(&out).expect("create output folder");
            let vocab: String = tr.vocab.iter().map(|(w, c)| format!("{w}\t{c}\n")).collect();
            fs::write(out.join("syllables.tsv"), vocab).expect("write syllables.tsv");
            let marked: String = tr.marked.iter().map(|(w, c)| format!("{w}\t{c}\n")).collect();
            fs::write(out.join("marked.tsv"), marked).expect("write marked.tsv");
            tr.lm.save(&out.join("vi.lm")).expect("write vi.lm");
            fs::write(out.join("holdout.txt"), tr.holdout.join("\n") + "\n").expect("write holdout.txt");
            println!(
                "trained {} in {:.1}s: {} sentences, {} syllables ({} distinct), {} pairs; {} held out",
                out.display(),
                t.elapsed().as_secs_f64(),
                tr.lm.sentences,
                tr.lm.total,
                tr.vocab.len(),
                tr.lm.bi.len(),
                tr.holdout.len()
            );
            // A held-out sentence with a refused word is left out of the test
            // sets, so say which ones: a common word here is a rules bug.
            let mut refused: std::collections::HashMap<String, u32> = Default::default();
            let mut dropped = 0;
            for s in &tr.holdout {
                let words = jpkcore::viet::refused_words(s);
                dropped += usize::from(!words.is_empty());
                for w in words {
                    *refused.entry(w).or_insert(0) += 1;
                }
            }
            let mut refused: Vec<(String, u32)> = refused.into_iter().collect();
            refused.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let top: Vec<String> = refused.iter().take(15).map(|(w, n)| format!("{w} {n}")).collect();
            println!("  {dropped} held-out sentences left out of the test sets, words refused by the spelling rules: {}", top.join(", "));
            fs::create_dir_all("tests/vi").expect("create tests/vi");
            for (style, name) in [(jpkcore::viet::Style::Telex, "telex"), (jpkcore::viet::Style::Vni, "vni"), (jpkcore::viet::Style::Plain, "plain")] {
                let rows: Vec<String> = tr
                    .holdout
                    .iter()
                    .filter_map(|s| jpkcore::viet::type_sentence(s, style))
                    .take(400)
                    .map(|(k, w)| format!("{k}\t{w}"))
                    .collect();
                let header = format!("# Vietnamese typed in {name}, from held-out Tatoeba sentences (CC-BY 2.0 FR). Generated by `jpk train-vi`.\n");
                fs::write(format!("tests/vi/{name}.tsv"), header + &rows.join("\n") + "\n").expect("write test set");
                println!("  tests/vi/{name}.tsv: {} sentences", rows.len());
            }
        }
        Some("train-en") => {
            let corpus = PathBuf::from(args.get(2).map(String::as_str).unwrap_or("data/raw/eng_sentences.tsv"));
            let out = PathBuf::from(args.get(3).map(String::as_str).unwrap_or("data/jpk.enlm"));
            let dict = Dict::load(&dict_path()).unwrap_or_else(|e| {
                eprintln!("cannot load {}: {e}\nrun `jpk build` first", dict_path().display());
                std::process::exit(1);
            });
            let t = Instant::now();
            let lm = Lm::train_english(&dict, &corpus, 2).unwrap_or_else(|e| {
                eprintln!("train-en failed: {e}");
                std::process::exit(1);
            });
            lm.save(&out).expect("write model");
            let size = fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
            println!(
                "trained {} in {:.1}s: {} sentences, {} words, {} word pairs, {:.1} MB",
                out.display(),
                t.elapsed().as_secs_f64(),
                lm.sentences,
                lm.total,
                lm.bi.len(),
                size as f64 / 1e6
            );
        }
        Some("train") => {
            let corpus = PathBuf::from(args.get(2).map(String::as_str).unwrap_or("data/raw/jpn_sentences.tsv"));
            let out = PathBuf::from(args.get(3).map(String::as_str).unwrap_or("data/jpk.lm"));
            let dict = Dict::load(&dict_path()).unwrap_or_else(|e| {
                eprintln!("cannot load {}: {e}\nrun `jpk build` first", dict_path().display());
                std::process::exit(1);
            });
            let t = Instant::now();
            let holdout = PathBuf::from("data/holdout.tsv");
            let lm = Lm::train(&dict, &corpus, Some(&holdout), 100).unwrap_or_else(|e| {
                eprintln!("train failed: {e}");
                std::process::exit(1);
            });
            lm.save(&out).expect("write model");
            let size = fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
            println!(
                "trained {} in {:.1}s: {} sentences, {} words, {} word pairs, {} gap pairs, {:.1} MB",
                out.display(),
                t.elapsed().as_secs_f64(),
                lm.sentences,
                lm.total,
                lm.bi.len(),
                lm.skip.len(),
                size as f64 / 1e6
            );
        }
        Some("serve") => {
            // Web demo on http://localhost:<port>. Learning goes to its own file
            // so the demo never touches data/user.tsv.
            let port: u16 = args.get(2).and_then(|p| p.parse().ok()).unwrap_or(8787);
            let demo_user = PathBuf::from(env::var("JPK_DEMO_USER").unwrap_or_else(|_| "data/demo_user.tsv".into()));
            let mut engine = load_engine();
            if let Ok(u) = UserDict::load(&demo_user) {
                engine.user = u;
            }
            if let Err(e) = jpkcore::server::serve(engine, port, &demo_user) {
                eprintln!("server failed: {e}");
                std::process::exit(1);
            }
        }
        Some("dict-test") => {
            // jpk dict-test [all|en|ja] [--en N] [--ja N]
            let which = args.get(2).map(String::as_str).filter(|w| ["all", "en", "ja"].contains(w)).unwrap_or("all");
            let num = |flag: &str, d: usize| {
                args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(d)
            };
            let engine = load_engine();
            match jpkcore::dicttest::run(&engine, which, num("--en", usize::MAX), num("--ja", 20000), Path::new("data/reports")) {
                Ok(summary) => print!("{summary}"),
                Err(e) => {
                    eprintln!("dict-test failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some("calibrate") => {
            // For each threshold: how many segments would be auto-applied, how
            // often those are right, and how many wrong segments get flagged.
            let engine = load_engine();
            let files: Vec<String> = if args.len() > 2 {
                args[2..].to_vec()
            } else {
                vec!["data/holdout.tsv".into(), "tests/mixed.tsv".into()]
            };
            let thresholds = [0, 250, 500, 750, 1000, 1500, 2000, 2500, 3000, 4000, 6000];
            // (margin, correct) for every non-punctuation segment
            let mut segs: Vec<(i32, bool)> = Vec::new();
            for f in &files {
                let tests = read_tests(Path::new(f));
                let mut exact = 0;
                for (input, want) in &tests {
                    let conv = engine.convert(input, false);
                    if conv.text == *want {
                        exact += 1;
                    }
                    let got: Vec<char> = conv.text.chars().collect();
                    let matched = lcs_matched(&got, &want.chars().collect::<Vec<_>>());
                    let mut off = 0;
                    let mut prev_en = false;
                    for s in &conv.segments {
                        let is_en = s.kind == jpkcore::Kind::En;
                        if is_en && prev_en {
                            off += 1;
                        }
                        prev_en = is_en;
                        let len = s.text.chars().count();
                        let ok = matched[off..off + len].iter().all(|&m| m);
                        off += len;
                        if s.kind != jpkcore::Kind::Sym {
                            segs.push((s.margin, ok));
                        }
                    }
                }
                println!("{f}: {exact}/{} sentences exact ({:.1}%)", tests.len(), 100.0 * exact as f64 / tests.len().max(1) as f64);
            }
            let wrong = segs.iter().filter(|s| !s.1).count();
            println!("\n{} segments, {} wrong ({:.1}%)", segs.len(), wrong, 100.0 * wrong as f64 / segs.len().max(1) as f64);
            println!("threshold | auto-applied | auto precision | flagged | wrong segments caught");
            for t in thresholds {
                let auto: Vec<_> = segs.iter().filter(|s| s.0 >= t).collect();
                let auto_ok = auto.iter().filter(|s| s.1).count();
                let flagged = segs.len() - auto.len();
                let caught = segs.iter().filter(|s| s.0 < t && !s.1).count();
                println!(
                    "{:>9} | {:>11.1}% | {:>13.2}% | {:>6.1}% | {:>6.1}%",
                    t,
                    100.0 * auto.len() as f64 / segs.len().max(1) as f64,
                    100.0 * auto_ok as f64 / auto.len().max(1) as f64,
                    100.0 * flagged as f64 / segs.len().max(1) as f64,
                    100.0 * caught as f64 / wrong.max(1) as f64
                );
            }
        }
        Some("explain") => {
            // Debug: jpk explain <input> typed=surface typed=surface ...
            let engine = load_engine();
            let Some(input) = args.get(2) else {
                eprintln!("usage: jpk explain <input> typed=surface ...");
                std::process::exit(1);
            };
            let parts: Vec<&str> = args[3..].iter().map(String::as_str).collect();
            println!("best: {}  (cost {})", engine.convert(input, false).text, engine.convert(input, false).cost);
            match engine.explain(input, &parts) {
                Ok((lines, total)) => {
                    for l in lines {
                        println!("  {l}");
                    }
                    println!("forced total: {total}");
                }
                Err(e) => println!("error: {e}"),
            }
        }
        Some("pair") => {
            // Debug: corpus counts and cost delta for word pairs, e.g. `jpk pair 昨日 の`
            let engine = load_engine();
            let Some(lm) = &engine.lm else {
                eprintln!("no word-pair model; run `jpk train`");
                std::process::exit(1);
            };
            let sid_of = |w: &str| engine.dict.entries.iter().find(|e| engine.dict.surface(e) == w).map(|e| e.sid);
            for pair in args[2..].chunks(2) {
                let (Some(a), Some(b)) = (pair.first(), pair.get(1)) else { break };
                match (sid_of(a), sid_of(b)) {
                    (Some(x), Some(y)) => {
                        let c12 = lm.bi.get(&(((x as u64) << 32) | y as u64)).copied().unwrap_or(0);
                        println!(
                            "{a} + {b}: c1={} c2={} pair={c12} delta={}",
                            lm.uni[x as usize],
                            lm.uni[y as usize],
                            lm.delta(x, y, &engine.lm_params)
                        );
                    }
                    _ => println!("{a} + {b}: not in dictionary"),
                }
            }
        }
        Some("convert") => {
            let engine = load_engine_with_user();
            for a in &args[2..] {
                show(&engine, a);
            }
        }
        Some("repl") => {
            let mut engine = load_engine_with_user();
            println!("Type text to convert. Teach it with:");
            println!("  :N M      pick candidate M for segment N");
            println!("  :N=text   make segment N become text (new words too)");
            println!("  :N-       forget what was learned for segment N");
            let stdin = io::stdin();
            let mut last = String::new();
            print!("> ");
            io::stdout().flush().ok();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                let line = line.trim_end().to_string();
                if let Some(cmd) = line.strip_prefix(':') {
                    if last.is_empty() {
                        println!("convert something first");
                    } else {
                        let conv = engine.convert(&last, true);
                        let (num, rest) = cmd.split_at(cmd.find(|c: char| !c.is_ascii_digit()).unwrap_or(cmd.len()));
                        match (num.parse::<usize>().ok().and_then(|i| conv.segments.get(i)), rest) {
                            (Some(seg), "-") => {
                                let gone = engine.user.forget(&seg.key, &seg.text);
                                println!("{}", if gone { "forgotten" } else { "nothing learned there" });
                            }
                            (Some(seg), r) if r.starts_with('=') => {
                                engine.learn(&last, seg.start, seg.end, &r[1..]);
                            }
                            (Some(seg), r) => match r.trim().parse::<usize>().ok().and_then(|j| seg.candidates.get(j)) {
                                Some(c) => {
                                    let c = c.clone();
                                    engine.learn(&last, seg.start, seg.end, &c);
                                }
                                None => println!("usage: :N M  (M = candidate number)"),
                            },
                            (None, _) => println!("no such segment"),
                        }
                        if let Err(e) = engine.user.save(&user_path()) {
                            println!("could not save {}: {e}", user_path().display());
                        }
                        show(&engine, &last);
                    }
                } else if !line.trim().is_empty() {
                    last = line.clone();
                    show(&engine, &line);
                }
                print!("> ");
                io::stdout().flush().ok();
            }
        }
        Some("learn-test") => {
            // Always starts from an empty user dictionary; never touches data/user.tsv.
            let mut engine = load_engine();
            let path = PathBuf::from(args.get(2).map(String::as_str).unwrap_or("tests/learning.tsv"));
            learn_test(&mut engine, &path);
            let mixed = read_tests(Path::new("tests/mixed.tsv"));
            let mut still = 0;
            for (i, w) in &mixed {
                let got = engine.convert(i, false).text;
                if got == *w {
                    still += 1;
                } else {
                    println!("  changed/failing after learning: {i} -> {got}");
                }
            }
            println!("mixed set after learning: {still}/{} exact", mixed.len());
        }
        Some("eval") => {
            let engine = load_engine();
            let path = PathBuf::from(args.get(2).map(String::as_str).unwrap_or("tests/mixed.tsv"));
            let tests = read_tests(&path);
            let variants = load_variants(Path::new("tests/variants.tsv"));
            // --dump <file>: write got<TAB>want<TAB>input for every case (same format `jpk score` reads).
            let mut dump = args.iter().position(|a| a == "--dump").and_then(|i| args.get(i + 1)).map(|p| fs::File::create(p).expect("create dump file"));
            let (mut ok, mut lenient) = (0, 0);
            for (input, want) in &tests {
                let conv = engine.convert(input, true);
                if let Some(f) = dump.as_mut() {
                    writeln!(f, "{}\t{want}\t{input}", conv.text).ok();
                }
                if conv.text == *want {
                    ok += 1;
                    lenient += 1;
                } else if normalize_variants(&conv.text, &variants) == normalize_variants(want, &variants) {
                    lenient += 1;
                    println!("VARIANT {input}\n     got  {}\n     want {want}", conv.text);
                } else {
                    println!("FAIL {input}\n     got  {}\n     want {want}", conv.text);
                }
            }
            let pc = |a: usize| 100.0 * a as f64 / tests.len().max(1) as f64;
            println!("\n{ok}/{} exact ({:.1}%)", tests.len(), pc(ok));
            println!("{lenient}/{} exact or accepted variant ({:.1}%, tests/variants.tsv)", tests.len(), pc(lenient));
        }
        Some("score") => {
            // Score another system's output with the same rules as `eval`.
            // Lines: got<TAB>want[<TAB>input].
            let path = PathBuf::from(args.get(2).map(String::as_str).unwrap_or_else(|| {
                eprintln!("usage: jpk score <got\\twant.tsv>");
                std::process::exit(2)
            }));
            let variants = load_variants(Path::new("tests/variants.tsv"));
            let text = fs::read_to_string(&path).expect("read score file");
            let (mut n, mut ok, mut lenient) = (0, 0, 0);
            for line in text.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
                let mut f = line.split('\t');
                let (Some(got), Some(want)) = (f.next(), f.next()) else { continue };
                n += 1;
                if got == want {
                    ok += 1;
                    lenient += 1;
                } else if normalize_variants(got, &variants) == normalize_variants(want, &variants) {
                    lenient += 1;
                }
            }
            let pc = |a: usize| 100.0 * a as f64 / n.max(1) as f64;
            println!("{ok}/{n} exact ({:.1}%)", pc(ok));
            println!("{lenient}/{n} exact or accepted variant ({:.1}%, tests/variants.tsv)", pc(lenient));
        }
        Some("mozc-eval") => {
            let engine = load_engine();
            let path = PathBuf::from(args.get(2).map(String::as_str).unwrap_or("data/raw/evaluation.tsv"));
            let text = fs::read_to_string(&path).expect("read evaluation.tsv");
            let (mut n, mut ok) = (0, 0);
            let (mut an, mut aok) = ([0usize; 2], [0usize; 2]);
            // Same rules, but "Conversion Expected" judged on the first result only
            // (how this command scored before whole-sentence alternatives existed).
            let mut strict_ok = [0usize; 2];
            let verbose = args.iter().any(|a| a == "-v");
            for line in text.lines().filter(|l| !l.starts_with('#')) {
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() < 3 || f[1].is_empty() {
                    continue;
                }
                n += 1;
                let got = engine.convert(f[1], false).text;
                if got == f[2] {
                    ok += 1;
                }
                // Mozc's real check. Match / Not Match use a regex on the
                // output; "Conversion Expected [N]" wants the text within the
                // top N. We only have the top 1, so we judge Expected strictly
                // (top 1 must equal it). Prediction rows are skipped.
                let (Some(cmd), Some(arg)) = (f.get(3), f.get(4)) else { continue };
                // "Conversion Expected N": the answer must be among the first N
                // whole-sentence candidates (N defaults to 1).
                let top_n: usize = cmd.strip_prefix("Conversion Expected").map(|r| r.trim().parse().unwrap_or(1)).unwrap_or(1);
                let pass = if cmd.starts_with("Conversion Expected") {
                    Some(got == *arg || (top_n > 1 && engine.convert_nbest(f[1], false, top_n.min(1000)).alternatives.iter().any(|(t, _)| t == arg)))
                } else if cmd.starts_with("Conversion") {
                    simple_regex(arg, &got).map(|hit| if cmd.contains("Not") { !hit } else { hit })
                } else {
                    None
                };
                if let Some(pass) = pass {
                    let bucket = if f[0].starts_with("OK") { 0 } else { 1 };
                    an[bucket] += 1;
                    let strict = if cmd.starts_with("Conversion Expected") { got == *arg } else { pass };
                    strict_ok[bucket] += strict as usize;
                    if pass {
                        aok[bucket] += 1;
                    } else if verbose {
                        println!("{}\n  got  {got}\n  rule {cmd} {arg}", f[1]);
                    }
                }
            }
            let pc = |a: usize, b: usize| 100.0 * a as f64 / b.max(1) as f64;
            println!("Mozc evaluation set: {ok}/{n} same as Mozc's output ({:.1}%)", pc(ok, n));
            println!("  rules Mozc passes:   {}/{} pass ({:.1}%)   first result only: {}/{} ({:.1}%)", aok[0], an[0], pc(aok[0], an[0]), strict_ok[0], an[0], pc(strict_ok[0], an[0]));
            println!("  rules Mozc fails:    {}/{} pass ({:.1}%)   first result only: {}/{} ({:.1}%)", aok[1], an[1], pc(aok[1], an[1]), strict_ok[1], an[1], pc(strict_ok[1], an[1]));
        }
        Some("bench") => {
            let engine = load_engine();
            let path = PathBuf::from(args.get(2).map(String::as_str).unwrap_or("tests/mixed.tsv"));
            let tests = read_tests(&path);
            // warm up
            for (i, _) in &tests {
                engine.convert(i, true);
            }
            let mut lat: Vec<f64> = Vec::new();
            let mut full: Vec<f64> = Vec::new();
            for _round in 0..5 {
                for (input, _) in &tests {
                    let cs: Vec<char> = input.chars().collect();
                    for k in 1..=cs.len() {
                        let prefix: String = cs[..k].iter().collect();
                        let t = Instant::now();
                        let c = engine.convert(&prefix, true);
                        std::hint::black_box(&c);
                        lat.push(t.elapsed().as_secs_f64() * 1e6);
                    }
                    let t = Instant::now();
                    std::hint::black_box(engine.convert(input, true));
                    full.push(t.elapsed().as_secs_f64() * 1e6);
                }
            }
            let pct = |v: &mut Vec<f64>, p: f64| {
                v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                v[((v.len() as f64 - 1.0) * p) as usize]
            };
            let avg = |v: &Vec<f64>| v.iter().sum::<f64>() / v.len() as f64;
            println!("per keystroke ({} samples): avg {:.0} µs  p50 {:.0} µs  p99 {:.0} µs  max {:.0} µs",
                lat.len(), avg(&lat), pct(&mut lat, 0.5), pct(&mut lat, 0.99), pct(&mut lat, 1.0));
            // By length: what a key costs in the middle of a long text.
            let long = tests.iter().map(|(i, _)| i.as_str()).collect::<Vec<_>>().join(" ");
            for len in [25, 50, 100, 200] {
                let prefix: String = long.chars().take(len).collect();
                let time = |f: &dyn Fn()| {
                    let mut v: Vec<f64> = (0..100).map(|_| { let t = Instant::now(); f(); t.elapsed().as_secs_f64() * 1e6 }).collect();
                    pct(&mut v, 0.5)
                };
                println!("{len:>4} characters: text {:.0} µs  with choices {:.0} µs",
                    time(&|| { std::hint::black_box(engine.convert_text(&prefix)); }),
                    time(&|| { std::hint::black_box(engine.convert(&prefix, true)); }));
            }
            println!("full sentence ({} samples): avg {:.0} µs  p99 {:.0} µs",
                full.len(), avg(&full), pct(&mut full, 0.99));
        }
        _ => println!("{USAGE}"),
    }
}
