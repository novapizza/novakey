//! Types every line of stdin through the app's key handling, auto-commit
//! included, and prints what the app would receive, one line each.
//!
//!   type_lines en|vi < keys.txt        (used by tests/run_passages.py)

use jpk_compose::{Composer, Key, Outcome};
use jpkcore::WordLang;
use std::io::{self, BufRead, Write};
use std::path::Path;

fn main() {
    let lang = match std::env::args().nth(1).as_deref() {
        Some("en") => WordLang::English,
        Some("vi") => WordLang::Vietnamese,
        _ => panic!("usage: type_lines en|vi"),
    };
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../mixed/data");
    let mut engine = jpkcore::loader::load_engine_pair(&data, lang).expect("engine data");
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let mut c = Composer::new();
        let mut sent = String::new();
        for k in line.expect("stdin").chars() {
            let key = if k == ' ' { Key::Space } else { Key::Char(k) };
            match c.key(&mut engine, key) {
                Outcome::Commit { text, .. } => sent += &text,
                Outcome::PassThrough => sent.push(k),
                Outcome::Handled => {}
            }
        }
        sent += &c.take_commit().unwrap_or_default();
        writeln!(out, "{sent}").expect("stdout");
    }
}
