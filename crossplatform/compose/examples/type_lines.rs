//! Types every line of stdin the way the app does and prints what a text field
//! ends up with, one line each. How much text each key took back goes to stderr.
//!
//!   type_lines en|vi|ko|vi-ko < keys.txt        (used by tests/run_passages.py)

use jpk_compose::{Composer, Key, KoreanComposer, Outcome};
use jpkcore::WordLang;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::time::Instant;

fn main() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../mixed/data");
    let korean = match std::env::args().nth(1).as_deref() {
        Some("ko") => Some(jpkcore::Korean::load(&data)),
        Some("vi-ko") => Some(jpkcore::Korean::load_with_vietnamese(&data, &data.join("vi"))),
        _ => None,
    };
    if let Some(engine) = korean {
        let mut engine = engine.expect("engine data");
        return type_all(|| {
            let mut c = KoreanComposer::new();
            move |engine: &mut jpkcore::Korean, key| c.key(engine, key)
        }, &mut engine);
    }
    let lang = match std::env::args().nth(1).as_deref() {
        Some("en") => WordLang::English,
        Some("vi") => WordLang::Vietnamese,
        _ => panic!("usage: type_lines en|vi|ko|vi-ko"),
    };
    let mut engine = jpkcore::loader::load_engine_pair(&data, lang).expect("engine data");
    type_all(|| {
        let mut c = Composer::new();
        move |engine: &mut jpkcore::Engine, key| c.key(engine, key)
    }, &mut engine);
}

/// `start` gives what handles the keys of one line.
fn type_all<E, F: FnMut(&mut E, Key) -> Outcome>(start: impl Fn() -> F, engine: &mut E) {
    let mut out = io::stdout().lock();
    let (mut erased, mut micros) = (Vec::new(), Vec::new());
    for line in io::stdin().lock().lines() {
        let mut press = start();
        let mut field = String::new();
        for k in line.expect("stdin").chars() {
            let key = if k == ' ' { Key::Space } else { Key::Char(k) };
            let before = Instant::now();
            let outcome = press(engine, key);
            micros.push(before.elapsed().as_micros() as usize);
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
