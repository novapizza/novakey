//! On-device user learning.
//!
//! Every time the user picks a candidate, we store (typed span, surface) with
//! the part-of-speech and the lattice cost it had. At conversion time each
//! learned entry becomes an extra lattice node whose cost is
//! `base - effective_bonus`. `learn` raises the bonus only as far as needed to
//! make the pick win in the sentence it was learned from. Keeping the bonus
//! minimal stops a learned word from taking over unrelated sentences.
//!
//! Context: the surface of the segment before the pick is stored too. A node
//! whose learned context matches its predecessor gets an extra bonus inside
//! Viterbi.

use crate::engine::Kind;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Learned {
    /// Lowercased typed span (romaji / English letters / kana), spaces removed.
    pub key: String,
    pub surface: String,
    pub kind: Kind,
    pub lid: u16,
    pub rid: u16,
    /// Lattice cost of this surface when first learned (or a default for new words).
    pub base: i32,
    pub bonus: i32,
    pub count: u32,
    /// Tick of the last pick (used for decay).
    pub last: u64,
    /// Previous-segment surfaces seen with this pick.
    pub ctx: Vec<(String, u32)>,
    pub removed: bool,
    /// The pick applies only after one of the words in `ctx` ("^" = start of
    /// the input). Used for short words such as to / no / a, where a pick in
    /// one sentence must not change every other sentence.
    pub ctx_only: bool,
}

pub struct UserDict {
    pub items: Vec<Learned>,
    by_key: HashMap<String, Vec<u32>>,
    pub max_len: usize,
    pub tick: u64,
    /// Number of picks after which an unused bonus halves.
    pub half_life: f32,
}

impl Default for UserDict {
    fn default() -> Self {
        UserDict { items: Vec::new(), by_key: HashMap::new(), max_len: 0, tick: 0, half_life: 5000.0 }
    }
}

pub fn kind_str(k: Kind) -> &'static str {
    match k {
        Kind::Ja => "ja",
        Kind::En => "en",
        Kind::Vi => "vi",
        Kind::Ko => "ko",
        Kind::Num => "num",
        Kind::Sym => "sym",
        Kind::Kana => "kana",
        Kind::Lit => "lit",
    }
}

fn kind_from(s: &str) -> Kind {
    match s {
        "en" => Kind::En,
        "vi" => Kind::Vi,
        "ko" => Kind::Ko,
        "num" => Kind::Num,
        "sym" => Kind::Sym,
        "kana" => Kind::Kana,
        "lit" => Kind::Lit,
        _ => Kind::Ja,
    }
}

impl UserDict {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.items.iter().filter(|i| !i.removed).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn lookup(&self, key: &str) -> Option<&[u32]> {
        self.by_key.get(key).map(|v| v.as_slice())
    }

    pub fn find(&self, key: &str, surface: &str) -> Option<usize> {
        self.by_key
            .get(key)?
            .iter()
            .map(|&i| i as usize)
            .find(|&i| self.items[i].surface == surface && !self.items[i].removed)
    }

    #[inline]
    pub fn effective_bonus(&self, it: &Learned) -> i32 {
        let age = self.tick.saturating_sub(it.last) as f32;
        (it.bonus as f32 * 0.5f32.powf(age / self.half_life)) as i32
    }

    fn insert(&mut self, it: Learned) -> usize {
        let id = self.items.len();
        self.max_len = self.max_len.max(it.key.chars().count());
        self.by_key.entry(it.key.clone()).or_default().push(id as u32);
        self.items.push(it);
        id
    }

    /// Record a pick. Returns the item id.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        key: &str,
        surface: &str,
        kind: Kind,
        lid: u16,
        rid: u16,
        base: i32,
        step: i32,
        prev: Option<&str>,
    ) -> usize {
        self.tick += 1;
        let tick = self.tick;
        let id = match self.find(key, surface) {
            Some(id) => {
                let it = &mut self.items[id];
                // Re-anchor the decayed bonus, then strengthen.
                it.count += 1;
                it.last = tick;
                it.bonus += step;
                id
            }
            None => self.insert(Learned {
                key: key.to_string(),
                surface: surface.to_string(),
                kind,
                lid,
                rid,
                base,
                bonus: step,
                count: 1,
                last: tick,
                ctx: Vec::new(),
                removed: false,
                ctx_only: false,
            }),
        };
        if let Some(p) = prev {
            let it = &mut self.items[id];
            match it.ctx.iter_mut().find(|(c, _)| c == p) {
                Some(c) => c.1 += 1,
                None => {
                    it.ctx.push((p.to_string(), 1));
                    if it.ctx.len() > 16 {
                        it.ctx.sort_by(|a, b| b.1.cmp(&a.1));
                        it.ctx.truncate(16);
                    }
                }
            }
        }
        id
    }

    pub fn forget(&mut self, key: &str, surface: &str) -> bool {
        match self.find(key, surface) {
            Some(id) => {
                self.items[id].removed = true;
                true
            }
            None => false,
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        UserDict::write_text(path, &self.to_text())
    }

    /// The contents of the learning file. Separate from writing it, so a
    /// caller that must not wait for the disk can write it on another thread.
    pub fn to_text(&self) -> String {
        let mut o = format!("#jpk-user\t1\t{}\n", self.tick);
        for it in self.items.iter().filter(|i| !i.removed) {
            let (key, surface) = (clean(&it.key), clean(&it.surface));
            o += &format!(
                "U\t{key}\t{surface}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                kind_str(it.kind),
                it.lid,
                it.rid,
                it.base,
                it.bonus,
                it.count,
                it.last,
                it.ctx_only as u8
            );
            for (c, n) in &it.ctx {
                o += &format!("C\t{key}\t{surface}\t{}\t{n}\n", clean(c));
            }
        }
        o
    }

    /// Write `to_text` output, through a temporary file so a failed write
    /// never damages the old one.
    pub fn write_text(path: &Path, text: &str) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                fs::create_dir_all(dir)?;
            }
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, path)
    }

    /// Missing file = empty dictionary. Malformed lines are skipped.
    pub fn load(path: &Path) -> io::Result<UserDict> {
        let mut u = UserDict::new();
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(u),
            Err(e) => return Err(e),
        };
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f.first().copied() {
                Some("#jpk-user") => u.tick = f.get(2).and_then(|t| t.parse().ok()).unwrap_or(0),
                Some("U") if f.len() >= 10 => {
                    let p = |i: usize| f[i].parse::<i64>().unwrap_or(0);
                    u.insert(Learned {
                        key: f[1].to_string(),
                        surface: f[2].to_string(),
                        kind: kind_from(f[3]),
                        lid: p(4) as u16,
                        rid: p(5) as u16,
                        base: p(6) as i32,
                        bonus: p(7) as i32,
                        count: p(8) as u32,
                        last: p(9) as u64,
                        ctx: Vec::new(),
                        removed: false,
                        ctx_only: f.get(10) == Some(&"1"),
                    });
                }
                Some("C") if f.len() >= 5 => {
                    if let Some(id) = u.find(f[1], f[2]) {
                        u.items[id].ctx.push((f[3].to_string(), f[4].parse().unwrap_or(1)));
                    }
                }
                _ => {}
            }
        }
        Ok(u)
    }
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}
