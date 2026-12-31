//! Types every line of stdin the way the app does and prints what a text field
//! ends up with, one line each. How much text each key took back goes to stderr.
//!
//!   type_lines en|vi < keys.txt        (used by tests/run_passages.py)

use jpk_compose::{Composer, Key, Outcome};
use jpkcore::WordLang;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::time::Instant;

fn main() {
    let lang = match std::env::args().nth(1).as_deref() {
        Some("en") => WordLang::English,
        Some("vi") => WordLang::Vietnamese,
        _ => panic!("usage: type_lines en|vi"),
    };
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../mixed/data");
    let mut engine = jpkcore::loader::load_engine_pair(&data, lang).expect("engine data");
    let mut out = io::stdout().lock();
    let (mut erased, mut micros) = (Vec::new(), Vec::new());
    for line in io::stdin().lock().lines() {
        let mut c = Composer::new();
        let mut field = String::new();
        for k in line.expect("stdin").chars() {
            let key = if k == ' ' { Key::Space } else { Key::Char(k) };
            let start = Instant::now();
            let outcome = c.key(&mut engine, key);
            micros.push(start.elapsed().as_micros() as usize);
            erased.push(0);
            match outcome {
                Outcome::PassThrough => field.push(k),
                Outcome::Handled => {}
                Outcome::Edit { backspaces, text } => {
                    for _ in 0..backspaces {
                        field.pop();
                    }
                    field += &text;
                    *erased.last_mut().unwrap() = backspaces;
                }
            }
        }
        writeln!(out, "{field}").expect("stdout");
    }
    for (name, v) in [("characters erased", &mut erased), ("microseconds", &mut micros)] {
        v.sort_unstable();
        let at = |p: f64| v[((v.len().max(1) - 1) as f64 * p) as usize];
        let mean = v.iter().sum::<usize>() as f64 / v.len() as f64;
        eprintln!("{name} per key: mean {mean:.2}  p50 {}  p90 {}  p99 {}  max {}", at(0.5), at(0.9), at(0.99), at(1.0));
    }
}
