# NovaKey — Windows port (Rust)

Standalone Windows build of the NovaKey Vietnamese Telex IME. The macOS Swift
app (`../Sources`, `../Tests`, `../Package.swift`) is **frozen and untouched** —
it serves only as the reference oracle for the engine's behavior.

## Layout

```
crossplatform/
├── core/      novakey-core — pure Telex engine, no OS deps (runs anywhere)
│   ├── src/{data,buffer,tone,spelling,engine}.rs, lib.rs
│   └── tests/parity.rs   — Rust port of ../Tests/run_tests.swift (the oracle)
└── windows/   novakey-win — the app: WH_KEYBOARD_LL hook + SendInput
    ├── build.rs             — embeds the app icon into the exe
    ├── assets/NovaKey.ico   — multi-size icon (16–256 px) from ../../Asset/NovaKeyLogo.svg
    └── src/{main,hook,sender,vk,tray,settings}.rs
```

## App icon

`assets/NovaKey.ico` is generated from `../Asset/NovaKeyLogo.svg` (the Nova
Suite NovaKey icon, which the macOS app also uses) as a 9-size icon (16/20/24/
32/40/48/64/128/256 px). `build.rs` embeds it via `winresource` as resource
id 1, so it is the Explorer file icon; `tray::app_icon()` loads the same
resource for the tray icon and window class. Regenerate after changing the logo:
render the SVG with its viewBox cropped to `80 80 864 864` to a 1024 px
transparent PNG (it uses blur filters, so use a browser, e.g. headless Edge with
`--default-background-color=00000000`), then:

```sh
python -c "from PIL import Image; Image.open(r'logo.png').convert('RGBA').save(r'windows/assets/NovaKey.ico', sizes=[(s,s) for s in (16,20,24,32,40,48,64,128,256)])"
```

The macOS `Resources/AppLogo.png` is the same cropped render; `Resources/AppIcon.icns`
is rendered at the SVG's full `0 0 1024 1024` viewBox (Apple's icon grid).

`novakey-core` is a manual, line-for-line reimplementation of the Swift engine
in `../Sources/NovaKey/Engine/`. Every character it emits is a single
precomposed NFC BMP scalar, so the Windows sender can treat
"1 replaced char = 1 UTF-16 unit = 1 backspace".

## Build & test

```sh
# From this directory (crossplatform/):
cargo test                       # 103 tests: 93 engine parity + 10 Windows unit
cargo test -p novakey-core       # engine parity only (runs on macOS/CI too)
cargo build -p novakey-win --release   # -> target/release/novakey.exe (~184 KB)
```

Run `novakey.exe`: it lives in the system tray (no window). Left-click the
tray icon or press **Ctrl+Shift+Z** to toggle Vietnamese input on/off;
right-click for the menu (toggle, Start with Windows, compatibility mode, quit).
Settings persist to `%APPDATA%\NovaKey\settings.json`.

### Per-app rules

Settings > **Apps** limits where Vietnamese typing runs: **All apps** (default),
**Only these** apps, or **All except** these. Apps are matched by exe name
(`zalo.exe`); add one from the list of open apps, or right-click the tray icon
in any app and toggle **Vietnamese in <app>**. Where NovaKey is paused the tray
badge shows **E** and the tooltip says so; your V/E choice is kept unchanged
for the other apps. Every Chrome window and installed web app shares
`chrome.exe`, so they can't be told apart.

### Abbreviations (gõ tắt)

Settings > **Abbreviations** > **Expand abbreviations** (off by default) turns
a short form plus **Tab** into its full text: `btw` → `by the way`,
`nz` → `New Zealand`. It works in both V and E mode, but not in apps paused by
the per-app rules. **Edit List…** opens the editor; abbreviations are 2–32
letters, matched in any case, and the expansion follows how you typed it
(`Btw` → `By the way`, `BTW` → `BY THE WAY`). In V mode an entry matches either
the keys you pressed (`omw`, even though Telex shows `ơm`) or the composed text
(`đc`). The Tab that expands is consumed (it does not also move the focus or
trigger shell completion); a Tab after anything else works as usual. It only
expands when typed right after a space, Enter, Tab, a click or a shortcut such
as Ctrl+C, so `x.btw` and `2btw` are left alone. The list is saved to
`%APPDATA%\NovaKey\abbreviations.txt` (one `abbreviation<TAB>expansion` per
line), which you can also edit by hand; NovaKey reads it at startup.

## Typing styles (ươ / uw-first)

The engine composes `ươ` from any of these, so both common Telex habits work:

| Keys        | Result  | How                                   |
|-------------|---------|---------------------------------------|
| `tuowngr`   | tưởng   | canonical: `uo` then one `w`          |
| `tuwongr`   | tưởng   | `uw`-first: `uw`→ư, then a plain `o`  |
| `tuwowngr`  | tưởng   | `uw` + `ow` (redundant `w` confirmed) |

This is **forward `ươ` linking** (a Windows-only addition — the frozen Swift
engine lacks it): an `o` typed right after a horned `ư` auto-takes the horn,
since `ư` and `ơ` always co-occur in Vietnamese. A later explicit `w` on that
`o` confirms rather than undoes it, so the escape mechanism (`noww`→`now`) and
English protection are untouched. See `core/tests/uw_style.rs`.

After `h`, `th` or `kh`, a final `uow` gives `uơ` (`thuowr`→thuở, `huow`→huơ).
Another letter turns it into `ươ`, so `thuowng`→thương still works.

Note: `tw`→`tư` is intentionally **not** supported (in both macOS and Windows) —
a bare consonant+`w` rule would wreck English words like `swift`, `two`, `twin`.
Type `uw` for a standalone `ư`.

## How it works

- The hook thread (`hook.rs`) owns the engine and installs `WH_KEYBOARD_LL` +
  `WH_MOUSE_LL`. The window thread (`main.rs`) has a hidden window for the tray,
  the toggle hotkey and an `EVENT_SYSTEM_FOREGROUND` WinEvent hook. It changes
  the engine only through a command queue, which the hook empties before each key.
- Each keydown is classified by `vk.rs` into a neutral `KeyClass`, then fed to
  `TelexEngine::process_key`. The result maps to:
  - `PassThrough` / `WordBreak` → `CallNextHookEx` (let the key through).
  - `Replace` → suppress the key, batch `N × VK_BACK` then per-UTF-16-unit
    `KEYEVENTF_UNICODE` in one `SendInput`.
  - `Restore` → suppress the key, emit the restore text, then re-inject the
    original word-break key at the end of the batch (injected input queues
    *behind* the original on Windows, so we append it to preserve order).
- English + Korean reads the standard Korean keyboard (2-beolsik) and decides which
  letters are Korean: `meetingdptj` is `meeting에서`. Shift+Space switches the last
  word and is remembered; there is no choice list. In a syllable being typed,
  Backspace takes one letter. If Windows' own Korean keyboard is set to Hangul,
  NovaKey leaves the keys to it.
- Vietnamese + Korean reads the same keys as Telex or 2-beolsik: `Haf Nooijdptj` is
  `Hà Nội에서`. English words stay as typed. Shift+Space goes round the readings
  that make sense: Korean, Vietnamese, English.
- The Japanese pairs (`ActivePair::Compose`) type into the app the same way, but
  `jpk-compose` corrects the sentence rather than one word. The app always shows
  exactly what stays, so Enter, Esc, arrows, a click, a shortcut or losing the
  focus just end the sentence. Letters stay as typed until they can only mean
  something else, as English does in English + Vietnamese.
- Tab after Japanese opens the choice list (`overlay.rs`) at the text cursor
  (`caret.rs`), at the word already shown: Enter keeps it, Tab or ↓ goes to the
  next one, 1 to 9 or Enter picks, ← → moves to another word, Esc closes.
  Without Japanese, Tab is the app's. The list ends with the English word (`some`
  for 染め); a pick is remembered. Shift+Space puts the last word in the other
  language, or back as it was typed (ì -> `if`).
- Backspace always deletes exactly one character and changes nothing before it
  (明日 -> 明). Typing can go on in the middle of a word: `tiế` + `ng` is tiếng.
- Vietnamese + Japanese follows the Telex settings (Quick Vietnamese, Bỏ dấu sau),
  and typing the key of a mark again takes it back: `iff` is `if`. Words that are
  common in English keep their double letter (`off`, `pass`), and a `w` that starts
  a word stays `w`, because Japanese needs it.
- In Vietnamese + Japanese, the previous five tokens help resolve ambiguous
  syllables without removing the other reading. Spaced romaji can split a
  doubled `t` (`mot te iru`), and a separate `wa` after a word can be the
  topic particle は. Typing `wa` alone still gives わ.
  Whole-word `konichiwa` and `konnichiwa` give こんにちは; `konbanwa`
  gives こんばんは. For Vietnamese, type `too` for `tô`, or press `o`
  once more (`tooo`) for literal `too`, even after a Japanese word.
  To evaluate, run `cargo build --release --bin jpk` and then
  `python tests/vi_eval.py --show 10` from `mixed`. The spaced Japanese sets
  measure recovery on previously correct conversions, not overall accuracy.
- In that pair a common English word that is also Japanese or Telex (`use`, `name`,
  `is`) stays English once the words before it are English (`goes_on_english` in
  `mixed/src/engine/vi.rs`). Only the words before it count, so a finished word
  does not change with the next one. `This`, `There`, `If`, `Is` and `Or`
  are also English as the first word of a sentence; Shift+Space gives Thí and Thể.
- Finished Japanese stays as it was at the space once a word of the other language
  follows (`finished_japanese`), and so does a word picked by hand. While more
  Japanese follows, its kanji can still change. A few short words that can be
  either (`da`, `he`) stay open.
- Shift+Space gives back typed letters only where they are an English word: hit by
  accident after `không` it is just a space.
- Each new sentence stays as typed until `focus.rs` has said it is not in a
  password field; there, the pairs do nothing and learn nothing.
- Self-injected events are tagged `dwExtraInfo = NOVAKEY_MAGIC` and skipped by
  the hook (equivalent of the macOS CGEventSource stateID). We do **not** skip
  all `LLKHF_INJECTED`.
- The session resets on mouse click and foreground change.

## Language pairs

Choose a pair in the tray menu or Settings: English + Vietnamese (the default),
English + Japanese, Vietnamese + Japanese, English + Korean, or Vietnamese +
Korean. The Japanese pairs load in the
background and use about 125 MB of memory. The first time, NovaKey downloads their
language data (about 14 MB) and switches when it is installed; the active pair
keeps working meanwhile. The data goes to `%APPDATA%\NovaKey\packs`, with its
licences in `NOTICES.txt`. Words you pick are remembered in
`%APPDATA%\NovaKey\user.tsv`, `user-vi.tsv`, `user-ko.tsv` and `user-vi-ko.tsv`, on
this PC only.

The packs are built by `packs/build_packs.py`. Their versions and SHA-256 hashes
are in `packs/packs.txt`, which is built into the exe, so nothing else gets
installed. They are in their own R2 bucket (`BASE_URL` in `windows/src/packs.rs`).
To test new packs before uploading them, use a local server:

```
python packs/build_packs.py
python -m http.server 8080 --bind 127.0.0.1 --directory target/packs
$env:NOVAKEY_PACKS_URL = "http://127.0.0.1:8080"; target\release\novakey.exe
```

**Licenses…** in Settings shows the notices of the libraries and the language data.
They are built into the exe, because an update replaces only the exe. After changing
dependencies or updating Rust, run `packs/exe_notices.py`.

`windows/tests/e2e.ps1` types into its own test windows through the real hook.
Quit NovaKey before running it.

## Browser URL-bar autocomplete

Inline autocomplete in browser address bars keeps its suggested suffix
*selected*, so our first backspace deletes that selection instead of the real
character (`dd`→`dđ`, `hôm`→`hoô`). NovaKey defeats this by prepending a
U+202F (narrow no-break space) to the injected batch and sending one extra
backspace: the U+202F collapses the selection, then the backspaces (now N+1)
delete it back out along with the real characters. It's self-correcting —
harmless when no selection is present.

Rather than the macOS AX/UI-Automation probe (COM from the hook thread is
timeout-risky), this is scoped to **browsers only**, detected by caching the
foreground process name on each `EVENT_SYSTEM_FOREGROUND` (chrome/msedge/
firefox/brave/opera/vivaldi/chromium/arc/iexplore). Toggle via the tray menu
("Fix browser URL autocomplete", default on).

## Known limitations

- A non-elevated low-level hook is **inert while an elevated app has focus**.
  Run NovaKey elevated to type into elevated apps.

## Reserved

A `linux/` crate (IBus/Fcitx) is a future one-line `members` addition to the
workspace `Cargo.toml`; it is intentionally not created yet.
