# Universal app: merging JPKeyboard into NovaKey

A guideline for whoever does the work, person or coding agent. Written
2026-12-24 against NovaKey 0.3.8 and JPKeyboard 0.2.5.

## Goal

One app, NovaKey, where the user picks a language pair. One shared Rust core,
and a thin native app for each OS.

| Pair | Engine | Typing style | Status |
|---|---|---|---|
| English + Vietnamese | `novakey-core` | In place | Shipping in NovaKey |
| English + Japanese | JPKeyboard | In place, by sentence | In NovaKey, not released |
| Vietnamese + Japanese | JPKeyboard | In place, by sentence | In NovaKey, early version |
| English + Korean | `mixed/src/ko` | In place, by sentence | In NovaKey, early version |
| Vietnamese + Korean | `mixed/src/ko` | In place, by sentence | In NovaKey, early version |
| English + Chinese | New module | Not decided | Scope not decided |

- **In place:** letters go straight into the app, and NovaKey fixes them with
  backspaces. One syllable at a time.
- **In place, by sentence:** the same, but a correction can reach back a few
  words, because the next word can decide what the last one meant. A popup shows
  only the choices for a word, on Tab. This replaced a floating box that held the
  text until Enter. "Compose" below and in the code means these pairs.

"JPKeyboard" below means the separate repo at
`Desktop/Code/Reference/JPKeyboard`. It has no git remote.

## Rules

1. **NovaKey is the host.** Its tray, settings, updater, signing, per-app
   rules and hotkey stay. JPKeyboard's versions of these are not copied.
2. **A Vietnamese-only user must notice nothing.** Same behaviour, no large
   download, no extra memory.
3. **One pair in memory at a time.** Never three languages at once.
4. **A module is compiled-in code plus a data pack.** Never download code or
   DLLs. Only data is downloaded.
5. **Engines contain no OS code.** That is what makes other platforms possible.
6. **Nothing slow in a hook callback.** No file access, no accessibility calls.
   Windows silently removes a slow hook.
7. **Typed text is never logged or sent anywhere.**
8. **Run `/security-review` before every commit** (NovaKey's `CLAUDE.md`).

## Decide before pushing anything

The NovaKey GitHub repo is **public** and MIT licensed. Local work can start
now, but these need an answer before the Phase 2 branch is pushed:

1. **Is it fine to publish the JPKeyboard engine source?** If not, keep it in
   a private repo and settle how CI gets it.
2. ~~The English word list.~~ Done: the CC BY-SA list is gone. The list is now
   counted from Tatoeba sentences (CC BY 2.0 FR), like the word models. Accuracy
   stayed the same.
3. ~~Notices.~~ Done: every pack holds `NOTICES.txt`, a copy of
   `mixed/THIRD-PARTY-NOTICES.txt`. The data is not covered by NovaKey's MIT
   licence.

## Target layout

```
NovaKey/crossplatform/
├── core/       novakey-core: Telex engine (exists)
├── mixed/      jpkcore: mixed-language engine      <- JPKeyboard src/
│   ├── data/   small source files; built packs are not committed
│   └── tests/  accuracy sets and scripts           <- JPKeyboard tests/
├── compose/    jpk-compose: composing keys         <- JPKeyboard compose/
└── windows/    novakey-win: the app
    └── src/
        ├── pairs.rs     NEW  pair list, active pair, switching
        ├── packs.rs     NEW  download, verify, install, remove
        ├── overlay.rs   <- JPKeyboard win/   choice list
        ├── caret.rs     <- JPKeyboard win/   finds the text cursor
        ├── focus.rs     <- JPKeyboard win/   password fields
        └── keys.rs      <- JPKeyboard win/   key to character
```

Keep the crate names `jpkcore` and `jpk-compose` during the merge. Rename
later, in a commit that does nothing else.

## How the pieces connect

```
key -> hook -> active pair ─┬─ InPlace: TelexEngine       -> backspaces + text
                            └─ Compose: Composer + Engine -> backspaces + text
```

```rust
enum PairId { EnVi, EnJa, ViJa }

enum ActivePair {
    InPlace(TelexEngine),
    Compose { engine: jpkcore::Engine, composer: Composer },
}
```

Use a plain enum, not a plugin trait. The compose pairs also have a choice list,
learning and a password check, and a shared interface would hide a difference the
hook must handle.

### Shared behaviour

| Topic | Rule |
|---|---|
| Hotkey | One toggle (default Ctrl+Space): active pair on or off. JPKeyboard's Alt+\` is dropped |
| Choosing a pair | Tray menu and Settings |
| Per-app rules | Apply to every pair |
| Password fields | Compose pairs pass keys straight through, and convert nothing in a new field before its check is answered. In-place behaviour stays as it is today |
| Tab | After Japanese, opens the choices; otherwise the app's. Abbreviations work with EN + VN only at first |
| Enter, Esc, arrows, click, shortcut, losing focus | End the word or sentence. The text stays as it is |
| Turning off or switching pair | The same |
| Vietnamese tone marks | The same spelling in every pair: hoà, khoẻ, thuỷ |
| Injected keys | One marker, `NOVAKEY_MAGIC`. Remove `JPK_MAGIC` |

## Known conflicts

- **Threads.** NovaKey runs its hooks on the window thread. JPKeyboard gives
  them their own thread, because finding the text cursor and checking for
  password fields can block. The merged app needs the separate hook thread.
  These NovaKey parts assume a single thread and must change:
  - `ENGINE`, `COMBO`, `ABBREVIATIONS` and `WORD` in `hook.rs` are
    `thread_local!`. Setters called from the window thread would silently
    change a different copy. Send messages to the hook thread instead.
  - `post_toggle` reads the `thread_local!` `MAIN_HWND`. Use an atomic.
  - `in_literal_field` calls `GetFocus`, which only sees its own thread's
    windows. Set a flag from the abbreviation editor instead.
  - The watchdog must reinstall hooks **on the hook thread**.
- **Build profile.** NovaKey builds for size (`opt-level = "z"`), JPKeyboard
  for speed (`3`). Keep `z` and override the engine:
  ```toml
  [profile.release.package.jpkeyboard]
  opt-level = 3
  ```
  Then run `jpk bench` and compare it with the JPKeyboard build.
- **Cargo files.** Remove `[workspace]` and `[profile]` from JPKeyboard's root
  `Cargo.toml`. Bring its static C runtime setting to
  `crossplatform/.cargo/config.toml`; CI builds from that folder.
- **Updater.** It extracts only `NovaKey.exe` from the release zip, so data
  added to that zip never reaches existing users. Packs need their own
  download.
- **Two Telex engines.** `novakey-core` and `mixed/src/viet.rs` read Telex
  separately. Of 935 words from JPKeyboard's Telex test set that both could
  be compared on, 8 differed:

  | Keys | `viet.rs` | `novakey-core` |
  |---|---|---|
  | `hoaf` `hoas` `khoas` `khoer` `oaf` `thoar` `toaf` | hòa hóa khóa khỏe òa thỏa tòa | hoà hoá khoá khoẻ oà thoả toà |
  | `thuowr` | thuở | thưở |

  The first row is two accepted spelling styles; pick one for both engines.
  In the second, thuở is the correct spelling, so `novakey-core` has a bug.
  Quick Vietnamese (`tw` -> tư) is also NovaKey only. Don't merge the engines
  now: one edits key by key, the other scores whole sentences. Share a test
  list instead.
- **Both apps running.** Two hooks would process the same keys. If the mutex
  `Local\JPKeyboard.SingleInstance` exists, ask the user to quit JPKeyboard.

## Data packs

- **Packs are per language, not per pair.** Both Japanese pairs share one.

  | Pack | Files | Size |
  |---|---|---|
  | `ja` | `jpk.dict`, `jpk.lm`, `jpk.enlm` | about 22 MB (about 15 MB zipped) |
  | `vi-mixed` | `vi/syllables.tsv`, `vi/marked.tsv`, `vi/vi.lm` | about 90 KB |
  | `ko` | `ko/ko.lm`, `en_words.txt`, `en_extra.txt` | about 1 MB (0.4 MB zipped) |

- **Location:** `%APPDATA%\NovaKey\packs\<name>\<version>\`.
- **Verification:** build each pack's version and SHA-256 into the exe. The
  exe is signed, so this proves the pack is genuine and matches the engine.
  Don't take the hash from the download server alone.
- **Install:** download to a temporary folder, check the hash, then move it
  into place. A failed download must leave the current pair working.
- **Missing pack:** installed when a pair needs it. **Damaged:** installed again,
  once. If that fails, the active pair stays and the user is told.
- **Hosting:** their own R2 bucket, as `<name>-<version>.zip`. A published
  file never changes: new content needs a new version.
- `jpk.dict` is not in git and its raw sources are about 250 MB, so CI can't
  build it today. Build packs by hand at first and record the exact inputs.

## Phases

Each phase ends with something that works. Don't start one until the previous
exit check passes.

### Phase 0: prepare
- [ ] Commit or finish open work in both repos. NovaKey is on
      `fix/restore-defaults-keys`; branch from an up-to-date `main`.
- [ ] Record baselines: NovaKey `cargo test --release`, and in JPKeyboard
      `python tests/exit_check.py record <dir>` plus `tests/run_passages.py`.
- [ ] Track `crossplatform/Cargo.lock` (ignored today), so builds repeat.
- [ ] Fix `thuowr` and choose the tone style, as separate NovaKey changes.

### Phase 1: hook thread, no visible change
- [ ] Move NovaKey's hooks to their own thread and fix the list above.
- [ ] Wrap the Telex engine in `ActivePair::InPlace`.

**Exit check:** all tests pass. By hand: Telex, toggle hotkey including
Ctrl+Shift, abbreviations and their editor, per-app rules, URL bar fix, and
typing after sleep.

This comes first because it is the riskiest change for existing users. Ship it
alone if possible.

### Phase 2: bring in the engine
- [ ] Copy `src/`, `compose/`, `tests/`, and the tracked `data/` files. Put
      the JPKeyboard commit id in the commit message.
- [ ] Fix the Cargo files and the paths inside the test scripts.
- [ ] From here, engine changes happen **only in NovaKey**. Mark JPKeyboard's
      README as moved. Two live copies will drift apart quickly.

**Exit check:** `exit_check.py compare` shows no differences except
`bench.txt`, and `bench` is about as fast as before.

### Phase 3: Japanese pairs in the app
- [ ] Bring in the overlay, cursor, password and key files.
- [ ] Add `ActivePair::Compose`, loading the pack from a local folder.
- [ ] Pair choice in the tray and Settings, saved in `settings.json`.
- [ ] Load a pair on a background thread, then swap it in on the hook thread.
      Until it is ready, the old pair keeps working.
- [ ] Badges: V, あ and VJ when on; E when off.
- [ ] Copy learning files from `%APPDATA%\JPKeyboard\` (`user.tsv`,
      `user-vi.tsv`) if present. Copy, never move or delete.

**Exit check:** JPKeyboard's `win/tests/e2e.ps1`, adapted, passes. Switching
pairs 20 times doesn't grow memory. With EN + VN active, memory matches
Phase 1. By hand: Slack, Teams, Chrome, Word, VS Code, Windows Terminal, a
password field.

### Phase 4: packs and release
- [x] `packs.rs`: download with progress, verify, install when a pair is chosen.
- [x] Upload the packs to the download server.
- [ ] Settings shows each pair's state: Installed, Download (15 MB), Remove.
- [ ] Ship the notices. Settle the public release decisions above.
- [ ] Release as a beta first.

**Exit check:** update from 0.3.8 on a clean PC keeps every setting. Test no
network, a cut-off download, and a damaged pack.

### Phase 5: macOS
- [ ] Expose the Rust core through a C interface and call it from Swift.
- [ ] Add the choice list and cursor lookup in Swift.
- [ ] Keep the Swift Telex engine until the Rust one passes
      `Tests/run_tests.swift`.
- [ ] Build packs into the same format; use the same pinned hashes.

### Phase 6: memory
A Japanese pair uses about 124 MB. Read the dictionary directly from disk
instead of unpacking it. Set the target by measuring on a real iPhone: Apple
doesn't publish the keyboard limit, and React Native's docs say 48 MB.

### Phase 7: phones and Linux
- **Android and iPhone:** hooks don't exist there. Each needs a real system
  keyboard that draws its own keys, using the same `core`, `mixed` and
  `compose`. Android first, because of the iPhone memory limit.
- **Linux:** a hook on X11. Wayland needs a Fcitx5 or IBus add-on.

Chinese is engine work and can run alongside Phases 5 to 7. The design is in
JPKeyboard's `docs/multilang-plan.md`.

### Korean
For native typists on the 2-beolsik layout. It has its own small engine instead
of the shared one that plan describes: keys give Hangul by fixed rules, so it
only decides which letters are Korean and which are English.
- [x] Engine, model and test sets (`mixed/README.md`), composer, Windows pair.
- [x] Vietnamese + Korean: the same engine with Telex as one more reading. It needs
      the `ko` pack and the published `vi-mixed` pack.
- [ ] Upload `ko-1.zip` to the packs bucket. Until then choosing either pair fails.
- [ ] Run `windows/tests/e2e.ps1`, and try it with Windows' own Korean keyboard on.
- [ ] By hand in Slack, Teams, Chrome, Word and Windows Terminal: almost every
      key rewrites the last syllable.
- [ ] Beta with native Korean typists.

## Not in this plan

- Three languages at once.
- Merging the two Telex engines.
- Plugins from other developers.
- Japanese flick input on phones.
