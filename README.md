# Word Hoard

Word Hoard is an ebook library and reading companion for the Linux desktop. It keeps my books, gets them onto my Kobo, and brings back what I do while reading: highlights, notes, handwriting, looked-up words and where I left off. Everything lives in one folder on my computer, with no cloud account in the middle.

I built it for my own reading workflow: a Kobo, Foliate on the desktop, Obsidian for notes and Anki for vocabulary. It does what that workflow needs, and it's shaped by my habits. If yours are similar, it may suit you too.

It's made only for the Linux desktop and makes no attempt to be cross-platform. It's written in Rust, with a native GTK 4 and libadwaita interface, and it uses what the desktop already provides: UDisks2 to notice and eject the Kobo, Flatpak for packaging, and portals for files.

Word Hoard was called Kollate until version 0.8. A Kollate library moves over by itself the first time Word Hoard starts.

![The Inbox: new highlights and handwritten markups, grouped by book](docs/screenshots/inbox.png)

## What it does

**Keeps the books.**
- Your books live in one folder (`~/Documents/Books` by default), arranged as `Author/Title (Year)/`.
- You can add EPUBs or import a Calibre library. Calibre's own files are only read.

**Puts them on the Kobo.**
- Books are converted to KEPUB as they're sent, with any broken chapters tidied on the way.
- Series, authors and descriptions on the Kobo are kept in step with the library.

**Brings back what you marked.**
- Highlights and notes come in from the Kobo's own reader, from KOReader and from Foliate, into one library.
- A book read in several places stays one book, and the same highlight is never counted twice.

**Keeps Foliate and the Kobo in step.** This is optional, for books on both.
- The place you read to most recently goes to the other reader.
- A highlight made in one is copied to the other, and deleting one deletes its copy.

**Reads handwriting.**
- Margin notes, underlines and notebook pages from a Kobo stylus are turned into text by a small vision model that runs on your computer.
- Marks you make with the pen file things for you: `*` stars a highlight, `?` tags it as a question, `#topic` tags it, and a circled word goes to Vocabulary.

**Collects vocabulary.**
- Words you look up on the Kobo come with the sentence you met them in and a definition from an offline Wiktionary.
- They become Anki cards that update without losing your progress.

**Sorts as you go.** New highlights land in an Inbox, where one key keeps, archives, stars or edits each one.

**Exports.** To Obsidian (a note per book, resynced after every import, keeping what you write below its marker line), Anki, JSON, CSV and Readwise CSV. A highlight can also become a quote card image.

## How it treats your data

- **No network.** Word Hoard never connects to the internet. Models and extra dictionaries are downloaded from links in Preferences, in your browser.
- **Careful with the Kobo.** It reads a copy of the Kobo's database, so you can eject any time. It writes to the Kobo only to send or remove books, to keep book details in step, and to sync reading positions and highlights when you've turned that on. It backs up the Kobo's database before every write. Eject from Word Hoard, so the Kobo knows the computer is done with it.
- **Your changes win.** Stars, tags and corrections you make in Word Hoard survive every import. A highlight deleted on the Kobo stays in Word Hoard, flagged.
- **One folder.** The library is your books folder plus a hidden `.word-hoard` folder holding the database, covers and images. Back it up or move it as a whole. If you sync it between computers, open it on only one at a time: the database is SQLite, and two copies changed at once can't be merged.

## Install

Download from the [latest release](https://github.com/andrew-lawlor/word-hoard/releases/latest).

**Flatpak (any distribution):**

```sh
flatpak install --user word-hoard.flatpak
flatpak run io.github.andrew_lawlor.WordHoard
```

**Debian or Ubuntu:** `sudo apt install ./word-hoard_<version>_amd64.deb`. This needs GTK 4.12 and libadwaita 1.5 or newer, as in Debian 13 and Ubuntu 24.04. The package includes `word-hoard-cli` and the English Wiktionary.

Releases are built and signed by [GitHub Actions](.github/workflows/release.yml). To check a download, run `gh attestation verify word-hoard.flatpak --repo andrew-lawlor/word-hoard`.

## Getting started

1. Start Word Hoard and plug in the Kobo. Tap *Connect* on the Kobo if it asks.
2. The import runs by itself. Clear the Inbox, and browse by book, tag or word.
3. Export to Obsidian or Anki with `Ctrl+E`.
4. Eject from Word Hoard when you're done.

The [user guide](docs/guide.md) covers the rest.

**Handwriting:**
- Pick a model in *Preferences → Handwriting*. Qwen3-VL 2B (2.7 GB) is the recommended one.
- Download its two files from the links there, and add them with **+**.
- New ink is then transcribed in the background after each import.
- It needs an x86-64 CPU with AVX2, which means roughly 2013 or later. A graphics card makes it faster.

**Foliate:**
- Highlights and progress import by themselves.
- Turn on position and highlight sync in *Preferences*.
- Keep the book closed in Foliate while the Kobo is connected, or Foliate may save over what Word Hoard writes.

## Compatibility

| Kobo | Firmware | Database | Stylus |
|---|---|---|---|
| Libra Colour | 4.45 | 176 | markups and notebooks tested |
| Elipsa 2E | 4.38 | 174 | markups and notebooks tested |
| Clara Colour | 4.42 | 176 | none |
| Clara 2E | 4.38 | 174 | none |

- **Other Kobos** should work. Word Hoard flags a database version it hasn't seen, and a [report](https://github.com/andrew-lawlor/word-hoard/issues/new?template=compatibility.yml) helps even when nothing broke.
- **Context sentences** for looked-up words need DRM-free books.
- **KOReader** needs version 2026.07 or newer. Its handwriting needs the [Pencil plugin](https://github.com/andrew-lawlor/pencil.koplugin).
- **Foliate** needs version 3.

## Command line

`word-hoard-cli` does most of what the app does, from a terminal:

```sh
word-hoard-cli import /run/media/$USER/KOBOeReader --dry-run
word-hoard-cli import /run/media/$USER/KOBOeReader
word-hoard-cli library
word-hoard-cli send /run/media/$USER/KOBOeReader --search "Odyssey"      # add --yes to write
word-hoard-cli sync-highlights /run/media/$USER/KOBOeReader             # add --yes to write
word-hoard-cli export obsidian ~/Vault/Books
word-hoard-cli export anki "Word Hoard.apkg" --highlights
```

Commands that write to the Kobo only show what they would do, unless you add `--yes`.

## Building

```sh
# Debian/Ubuntu build dependencies, plus Rust from https://rustup.rs
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev \
    cmake libclang-dev glslc spirv-headers libvulkan-dev   # the last line is for llama.cpp

./scripts/fetch-dictionary.sh   # once: download and build the dictionary
cargo run --release -p word-hoard
```

- `scripts/dev.sh` builds incrementally and installs a **Word Hoard (Dev)** launcher. The dev build has its own app ID, so it runs beside the Flatpak and opens the same library.
- `scripts/build-flatpak.sh` and `scripts/build-deb.sh` build the packages, and the release workflow runs the same scripts.
- After changing `Cargo.lock`, regenerate `flatpak/cargo-sources.json` with [flatpak-cargo-generator](https://github.com/flatpak/flatpak-builder-tools/tree/master/cargo).

```
crates/
  hoard-core/       the library, Kobo, KOReader and Foliate readers, sync, conversion, exports
  word-hoard-cli/   the command-line tool
  word-hoard/       the GTK 4 / libadwaita app
SPEC.md             design notes, the data model, and what was verified on real devices
```

Run `cargo test` and `cargo clippy --all-targets` before committing.

## License

Word Hoard is free software under the GNU General Public License v3.0 or later; see [LICENSE](LICENSE).

Definitions come from [Wiktionary](https://www.wiktionary.org/) (© Wiktionary contributors, compiled by [reader.dict](https://www.reader-dict.com/)), under [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/). The bundled dictionary is distributed under the same licence; see [THIRD-PARTY.md](crates/word-hoard/data/THIRD-PARTY.md). The books in the screenshots are [Standard Ebooks](https://standardebooks.org) editions, in the public domain.

Word Hoard isn't affiliated with Rakuten Kobo, KOReader, Foliate, reader.dict or the Wikimedia Foundation. "Kobo" is a trademark of Rakuten Kobo Inc.
