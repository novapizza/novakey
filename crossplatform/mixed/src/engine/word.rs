//! Word-language hooks: everything the core asks about the word language,
//! the space-separated language next to Japanese. Each hook dispatches to
//! the active language (`Engine::word_lang`): English (`en.rs`) or
//! Vietnamese (`vi.rs`).

use super::*;

/// Which language fills the word-language role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordLang {
    English,
    Vietnamese,
}

impl Engine {
    /// Whether a node of this kind belongs to the word language.
    #[inline]
    pub(super) fn is_word(&self, k: Kind) -> bool {
        k == self.word_kind()
    }

    /// The kind given to word-language nodes (and to new learned ASCII words).
    #[inline]
    pub(super) fn word_kind(&self) -> Kind {
        match self.word_lang {
            WordLang::English => Kind::En,
            WordLang::Vietnamese => Kind::Vi,
        }
    }

    /// Word-language nodes starting at input position `s`.
    pub(super) fn word_nodes(&self, scan: &Scan, s: usize, lim: usize, nodes: &mut Vec<Node>, starts: &mut Vec<u32>, lower: &mut String) {
        match self.word_lang {
            WordLang::English => self.en_nodes(scan, s, lim, nodes, starts, lower),
            WordLang::Vietnamese => self.vi_nodes(scan, s, lim, nodes, starts),
        }
    }

    /// Word-pair model id of a word-language node, and whether it is
    /// particle-like (see `EnParams::short_iso_only`).
    pub(super) fn word_id(&self, nd: &Node, chars: &[char], buf: &mut String) -> (u32, bool) {
        match self.word_lang {
            WordLang::English => self.en_id(nd, chars, buf),
            WordLang::Vietnamese => self.vi_id(nd, chars, buf),
        }
    }

    /// Extra cost of word `b` right after word `a`, on top of the chain bonus.
    #[inline]
    pub(super) fn word_pair(&self, lm: &Lm, a: (u32, bool), b: (u32, bool)) -> i32 {
        match self.word_lang {
            WordLang::English => self.en_pair(lm, a, b),
            WordLang::Vietnamese => self.vi_pair(lm, a, b),
        }
    }

    /// The word language's own word-pair model, if loaded.
    #[inline]
    pub(super) fn word_lm(&self) -> Option<&Lm> {
        match self.word_lang {
            WordLang::English => self.en.lm.as_ref(),
            WordLang::Vietnamese => self.vi.lm.as_ref(),
        }
    }

    /// Bonus when a word directly follows another word of the word language.
    #[inline]
    pub(super) fn word_chain_bonus(&self) -> i32 {
        match self.word_lang {
            WordLang::English => self.en.params.chain_bonus,
            WordLang::Vietnamese => self.vi.params.chain_bonus,
        }
    }

    /// Bonus for a word when the sentence already has a word earlier.
    #[inline]
    pub(super) fn word_context_bonus(&self) -> i32 {
        match self.word_lang {
            WordLang::English => self.en.params.context_bonus,
            WordLang::Vietnamese => self.vi.params.context_bonus,
        }
    }

    /// Penalty when a Japanese piece and the next word together spell one
    /// known word (see `forms_word`). Vietnamese words are whole tokens, so
    /// this never applies to them.
    #[inline]
    pub(super) fn word_split_penalty(&self) -> i32 {
        match self.word_lang {
            WordLang::English => self.en.params.split_penalty,
            WordLang::Vietnamese => 0,
        }
    }

    /// Whether input chars [a, b) spell one known word of the word language.
    pub(super) fn forms_word(&self, chars: &[char], a: usize, b: usize) -> bool {
        match self.word_lang {
            WordLang::English => self.en_forms_word(chars, a, b),
            WordLang::Vietnamese => false,
        }
    }

    /// Penalty when a short word that needs a following word (see
    /// `is_short_word`) is followed by something else or ends the input.
    #[inline]
    pub(super) fn word_tail_penalty(&self) -> i32 {
        match self.word_lang {
            WordLang::English => self.en.params.short_tail_penalty,
            WordLang::Vietnamese => 0,
        }
    }

    /// A short word that must be followed by another word (English: no, to, a).
    pub(super) fn is_short_word(&self, nd: &Node, chars: &[char], sp: &[bool]) -> bool {
        match self.word_lang {
            WordLang::English => self.en_is_short(nd, chars, sp),
            WordLang::Vietnamese => false,
        }
    }

    /// The typed letters [s, e) as the word language (the Shift+Space flip).
    pub(super) fn word_reading(&self, chars: &[char], s: usize, e: usize) -> Option<String> {
        match self.word_lang {
            WordLang::English => self.en_reading(chars, s, e),
            WordLang::Vietnamese => self.vi_reading(chars, s, e),
        }
    }

    /// Whether a pick for this typed key is learned only for the word before
    /// it (short words that belong to both languages).
    pub(super) fn ctx_only_key(&self, key: &str) -> bool {
        match self.word_lang {
            WordLang::English => self.en_ctx_only_key(key),
            WordLang::Vietnamese => false,
        }
    }
}
