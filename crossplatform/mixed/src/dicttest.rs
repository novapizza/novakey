//! Dictionary-wide regression tests (`jpk dict-test`).
//!
//! English test: every English word in the word list is typed inside a few
//! Japanese sentence frames, and must come out unchanged as an English
//! segment. Words are split into two groups:
//!   - not readable as romaji (bug, deploy): should be close to 100%;
//!   - readable as romaji (sake, kite, share): genuinely ambiguous, so the
//!     pass rate is tracked, and the list is the collision set to review.
//!
//! Japanese test: the most frequent words of the corpus are typed alone (as
//! kana) and must convert to themselves: top 1 for words without a frequent
//! homophone, top 3 for words that have one (機能 / 昨日).

use crate::engine::{Engine, Kind};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;
use std::time::Instant;

/// Sentence frames: `{}` is replaced by the English word.
pub const EN_FRAMES: [&str; 3] = ["kono{}womimasu", "{}shitekudasai", "ashitano{}nitsuite"];

pub struct EnResult {
    pub word: String,
    pub rank: usize,
    pub romaji: bool,
    /// How many frames kept the word unchanged.
    pub kept: usize,
    /// Output of the first frame that lost the word, if any.
    pub example_fail: Option<(String, String)>,
}

pub fn english(engine: &Engine, limit: usize) -> Vec<EnResult> {
    let mut out = Vec::new();
    for (rank, w) in engine.dict.en_words.iter().enumerate().take(limit) {
        // The engine keeps 1-2 letter words only when they cannot be romaji;
        // single letters are never words.
        if w.len() < 2 {
            continue;
        }
        let romaji = engine.is_romaji(w);
        let mut kept = 0;
        let mut example_fail = None;
        for f in EN_FRAMES {
            let input = f.replace("{}", w);
            let conv = engine.convert(&input, false);
            if conv.segments.iter().any(|s| s.kind == Kind::En && s.text == *w) {
                kept += 1;
            } else if example_fail.is_none() {
                example_fail = Some((input, conv.text));
            }
        }
        out.push(EnResult { word: w.clone(), rank, romaji, kept, example_fail });
    }
    out
}

pub struct JaResult {
    pub reading: String,
    pub word: String,
    pub count: u32,
    /// Another word with the same reading has >= 10% of this word's count.
    pub homophone: bool,
    /// 1-based position among the candidates; None = not offered.
    pub rank: Option<usize>,
    pub got: String,
}

pub fn japanese(engine: &Engine, limit: usize) -> Result<Vec<JaResult>, String> {
    let lm = engine.lm.as_ref().ok_or("needs the word-pair model (run `jpk train`)")?;
    let d = &engine.dict;
    let n_surf = d.n_surfaces as usize;

    // Cheapest entry (and its trie node = reading) for every surface.
    let mut best_entry: Vec<(i16, u32, u32)> = vec![(i16::MAX, u32::MAX, u32::MAX); n_surf];
    for node in 0..d.node_count() as u32 {
        let (a, b) = d.entry_index_range(node);
        for ei in a..b {
            let e = &d.entries[ei as usize];
            let slot = &mut best_entry[e.sid as usize];
            if e.cost < slot.0 {
                *slot = (e.cost, ei, node);
            }
        }
    }

    // Most frequent surfaces in the corpus (class ids are past n_surfaces).
    let mut sids: Vec<u32> = (0..n_surf as u32).filter(|&s| lm.uni[s as usize] > 0).collect();
    sids.sort_by(|a, b| lm.uni[*b as usize].cmp(&lm.uni[*a as usize]));

    let mut out = Vec::new();
    for sid in sids {
        if out.len() >= limit {
            break;
        }
        let (_, ei, node) = best_entry[sid as usize];
        if ei == u32::MAX {
            continue;
        }
        let word = d.surface(&d.entries[ei as usize]).to_string();
        let reading = d.reading(node);
        // Only words you would type as a whole: kana readings, a surface with
        // at least one letter character (no punctuation or digits alone).
        if reading.is_empty()
            || !reading.chars().all(|c| crate::romaji::is_hiragana(c) || c == 'ー')
            || word.is_ascii()
            || !word.chars().any(|c| c.is_alphabetic())
        {
            continue;
        }
        let count = lm.uni[sid as usize];
        let (a, b) = d.entry_index_range(node);
        let homophone = (a..b).any(|j| {
            let o = d.entries[j as usize].sid;
            o != sid && lm.uni.get(o as usize).copied().unwrap_or(0) * 10 >= count
        });
        let conv = engine.convert(&reading, true);
        let rank = if conv.text == word {
            Some(1)
        } else if conv.segments.len() == 1 {
            conv.segments[0].candidates.iter().position(|c| *c == word).map(|i| i + 1)
        } else {
            None
        };
        out.push(JaResult { reading, word, count, homophone, rank, got: conv.text });
    }
    Ok(out)
}

fn pct(a: usize, b: usize) -> f64 {
    100.0 * a as f64 / b.max(1) as f64
}

/// Runs the chosen tests, prints a summary and writes detailed reports
/// into `report_dir`. Returns the summary text.
pub fn run(engine: &Engine, which: &str, en_limit: usize, ja_limit: usize, report_dir: &Path) -> io::Result<String> {
    fs::create_dir_all(report_dir)?;
    let mut s = String::new();

    if which == "all" || which == "en" {
        let t = Instant::now();
        let all_res = english(engine, en_limit);
        let secs = t.elapsed().as_secs_f64();
        // 2-letter words that are also romaji (to, no, in, we) are Japanese by
        // design: the engine never offers them as English. Report them apart.
        let (by_design, res): (Vec<EnResult>, Vec<EnResult>) =
            all_res.into_iter().partition(|r| r.romaji && r.word.len() <= 2);
        let _ = writeln!(s, "== English words inside Japanese ({} words x {} frames, {secs:.1}s)", res.len(), EN_FRAMES.len());
        for (label, romaji) in [("not readable as romaji", false), ("readable as romaji (ambiguous)", true)] {
            let g: Vec<&EnResult> = res.iter().filter(|r| r.romaji == romaji).collect();
            let all = g.iter().filter(|r| r.kept == EN_FRAMES.len()).count();
            let any = g.iter().filter(|r| r.kept > 0).count();
            let _ = writeln!(
                s,
                "  {label:<32} {:>6} words | kept in all frames {:>5.1}% | in at least one {:>5.1}%",
                g.len(),
                pct(all, g.len()),
                pct(any, g.len())
            );
            // By frequency band: the common words matter most.
            for (lo, hi) in [(0usize, 1000usize), (1000, 10000), (10000, usize::MAX)] {
                let b: Vec<&&EnResult> = g.iter().filter(|r| r.rank >= lo && r.rank < hi).collect();
                if b.is_empty() {
                    continue;
                }
                let k = b.iter().filter(|r| r.kept == EN_FRAMES.len()).count();
                let band = if hi == usize::MAX { format!("rank {lo}+") } else { format!("rank {lo}-{hi}") };
                let _ = writeln!(s, "      {band:<14} {:>6} words | kept in all frames {:>5.1}%", b.len(), pct(k, b.len()));
            }
        }
        let _ = writeln!(
            s,
            "  excluded by design: {} two-letter words that are also romaji (e.g. {})",
            by_design.len(),
            by_design.iter().take(6).map(|r| r.word.as_str()).collect::<Vec<_>>().join(", ")
        );
        // Reports: failures of the clear group (bugs), and the collision list.
        let mut fail = String::from("rank\tword\tframes_kept\tinput\tgot\n");
        let mut coll = String::from("rank\tword\tframes_kept\tinput\tgot\n");
        for r in &res {
            if r.kept == EN_FRAMES.len() {
                continue;
            }
            let (inp, got) = r.example_fail.clone().unwrap_or_default();
            let line = format!("{}\t{}\t{}\t{}\t{}\n", r.rank, r.word, r.kept, inp, got);
            if r.romaji {
                coll.push_str(&line);
            } else {
                fail.push_str(&line);
            }
        }
        fs::write(report_dir.join("en_failures.tsv"), &fail)?;
        fs::write(report_dir.join("en_collisions.tsv"), &coll)?;
        let worst: Vec<String> = res
            .iter()
            .filter(|r| !r.romaji && r.kept < EN_FRAMES.len())
            .take(12)
            .map(|r| r.word.clone())
            .collect();
        if !worst.is_empty() {
            let _ = writeln!(s, "  most frequent clear-English failures: {}", worst.join(", "));
        }
        let amb: Vec<String> = res
            .iter()
            .filter(|r| r.romaji && r.kept < EN_FRAMES.len())
            .take(12)
            .map(|r| r.word.clone())
            .collect();
        if !amb.is_empty() {
            let _ = writeln!(s, "  most frequent ambiguous words lost:   {}", amb.join(", "));
        }
    }

    if which == "all" || which == "ja" {
        let t = Instant::now();
        let res = japanese(engine, ja_limit).map_err(io::Error::other)?;
        let secs = t.elapsed().as_secs_f64();
        let _ = writeln!(s, "\n== Common Japanese words typed alone ({} words, {secs:.1}s)", res.len());
        for (label, homo) in [("no frequent homophone", false), ("has a frequent homophone", true)] {
            let g: Vec<&JaResult> = res.iter().filter(|r| r.homophone == homo).collect();
            let at = |k: usize| g.iter().filter(|r| r.rank.is_some_and(|x| x <= k)).count();
            let _ = writeln!(
                s,
                "  {label:<26} {:>6} words | top1 {:>5.1}% | top3 {:>5.1}% | top10 {:>5.1}% | not offered {:>4.1}%",
                g.len(),
                pct(at(1), g.len()),
                pct(at(3), g.len()),
                pct(at(10), g.len()),
                pct(g.iter().filter(|r| r.rank.is_none()).count(), g.len())
            );
        }
        let target_ok = res
            .iter()
            .filter(|r| r.rank.is_some_and(|x| x <= if r.homophone { 3 } else { 1 }))
            .count();
        let _ = writeln!(
            s,
            "  meets target (top1, or top3 with homophone): {:.1}%",
            pct(target_ok, res.len())
        );
        let mut rep = String::from("count\treading\tword\thomophone\trank\tgot\n");
        let mut by_word: HashMap<&str, usize> = HashMap::new();
        for r in &res {
            *by_word.entry(r.word.as_str()).or_insert(0) += 1;
            let target = if r.homophone { 3 } else { 1 };
            if !r.rank.is_some_and(|x| x <= target) {
                let rank = r.rank.map(|x| x.to_string()).unwrap_or_else(|| "-".into());
                let _ = writeln!(rep, "{}\t{}\t{}\t{}\t{}\t{}", r.count, r.reading, r.word, r.homophone, rank, r.got);
            }
        }
        fs::write(report_dir.join("ja_failures.tsv"), &rep)?;
        let worst: Vec<String> = res
            .iter()
            .filter(|r| !r.rank.is_some_and(|x| x <= if r.homophone { 3 } else { 1 }))
            .take(12)
            .map(|r| format!("{}→{}", r.reading, r.got))
            .collect();
        if !worst.is_empty() {
            let _ = writeln!(s, "  most frequent misses (reading→got): {}", worst.join(", "));
        }
    }
    let _ = writeln!(s, "\nreports: {}", report_dir.display());
    Ok(s)
}
