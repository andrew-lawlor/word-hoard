//! Developer CLI for Word Hoard: inspect a Kobo, import it into the library,
//! and list what the library holds.

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Parser, Subcommand};
use hoard_core::Library;
use hoard_core::kobo::{
    AnnotationKind, DeviceInfo, KoboDb, KoboSnapshot, find_kobo_db, is_tested_db_version,
};

#[derive(Parser)]
#[command(
    name = "word-hoard-cli",
    version,
    about = "Word Hoard command-line tools"
)]
struct Cli {
    /// Library database (default: ~/.local/share/word-hoard/library.db).
    #[arg(long, global = true)]
    library: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show the highlights, notes and vocab found on a Kobo (read-only).
    Inspect {
        /// Kobo mount point (e.g. /media/$USER/KOBOeReader) or KoboReader.sqlite file.
        path: PathBuf,
        /// Print the full snapshot as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print a Kobo's database layout (no rows, no serial number) to share in a compatibility report.
    Report {
        /// Kobo mount point or KoboReader.sqlite file.
        path: PathBuf,
        /// Write to this file instead of standard output.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Import highlights, notes and vocab into the library. Only reads from the Kobo.
    Import {
        /// Kobo mount point or KoboReader.sqlite file.
        path: PathBuf,
        /// Show what would change without saving anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show what the library contains.
    Library,
    /// Show where a reading position is in a book: its text, how far
    /// through, and the same place as a CFI (Foliate) and a Kobo span. Give
    /// the position as an EPUB CFI or a Kobo `chapter.xhtml#kobo.P.S`.
    Position {
        /// The EPUB or KEPUB the position is in.
        book: PathBuf,
        /// The position.
        at: String,
        /// Another copy of the book to find the same place in (the Kobo's
        /// copy for a CFI, the library's EPUB for a Kobo position).
        #[arg(long)]
        other: Option<PathBuf>,
    },
    /// Bring the reading position into step between a Kobo and Foliate: for
    /// books in both, the place read to most recently goes to the other.
    /// Shows what would change; nothing is written without --yes.
    SyncPositions {
        /// Kobo mount point (e.g. /run/media/$USER/KOBOeReader).
        mount: PathBuf,
        /// Foliate's data folder (found if not given).
        #[arg(long)]
        foliate: Option<PathBuf>,
        /// Write the positions (after backing up the Kobo's database).
        #[arg(long)]
        yes: bool,
    },
    /// Bring highlights into step between a Kobo and Foliate: for books in
    /// both, highlights in one are copied to the other, and notes, colours
    /// and deletions carry over. Shows what would change; nothing is written
    /// without --yes.
    SyncHighlights {
        /// Kobo mount point (e.g. /run/media/$USER/KOBOeReader).
        mount: PathBuf,
        /// Foliate's data folder (found if not given).
        #[arg(long)]
        foliate: Option<PathBuf>,
        /// Write the changes (after backing up the Kobo's database).
        #[arg(long)]
        yes: bool,
    },
    /// Send books to a Kobo (EPUBs converted to KEPUB). Shows what would be
    /// written; nothing is written without --yes.
    Send {
        /// Kobo mount point (e.g. /run/media/$USER/KOBOeReader).
        mount: PathBuf,
        /// Books whose title, author, series or tags match these words.
        #[arg(long)]
        search: Option<String>,
        /// Books by library ID (repeatable).
        #[arg(long = "book")]
        books: Vec<i64>,
        /// Write to the Kobo (after backing up its database).
        #[arg(long)]
        yes: bool,
        /// Send books already on the Kobo again, replacing their copy there.
        #[arg(long)]
        replace: bool,
    },
    /// Search books and highlights across the library.
    Search {
        /// Words to find; the last one may be the start of a word.
        #[arg(required = true)]
        words: Vec<String>,
        /// How many books and how many highlights to show.
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Import a Calibre library: books, metadata, tags, ratings and files.
    /// Calibre's own library is only read.
    ImportCalibre {
        /// The Calibre library folder (the one holding metadata.db).
        path: PathBuf,
        /// Hard-link files instead of copying them (same filesystem only).
        #[arg(long)]
        link: bool,
    },
    /// Add EPUB files (or folders of them) to the library's books folder.
    Add {
        /// Files or folders; folders are searched for .epub files.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Hard-link instead of copying (same filesystem only; else copies).
        #[arg(long)]
        link: bool,
    },
    /// Handwriting models for transcribing stylus markups (list them, or add files).
    Models {
        #[command(subcommand)]
        action: Option<ModelsAction>,
    },
    /// Transcribe stylus markups that haven't been read by the current model.
    Transcribe {
        /// Model to use (see `models`); default: the one chosen in the app,
        /// else the recommended one.
        #[arg(long)]
        model: Option<String>,
        /// Don't use the GPU.
        #[arg(long)]
        cpu: bool,
    },
    /// Find context sentences for Vocab Builder words in the books on a mounted Kobo.
    Contexts { mount: PathBuf },
    /// Build or query offline dictionaries.
    #[command(subcommand)]
    Dict(DictCommand),
    /// Export the library.
    Export {
        #[command(subcommand)]
        format: ExportFormat,
        /// Include archived highlights.
        #[arg(long, global = true)]
        archived: bool,
        /// Include words marked Known.
        #[arg(long, global = true)]
        known: bool,
    },
}

#[derive(Subcommand)]
enum ExportFormat {
    /// Sync notes into a folder of an Obsidian vault.
    Obsidian { folder: PathBuf },
    /// Write an Anki package (.apkg).
    Anki {
        output: PathBuf,
        /// Also add a deck of highlights.
        #[arg(long)]
        highlights: bool,
    },
    /// Full JSON backup.
    Json { output: PathBuf },
    /// Highlights as CSV.
    Csv { output: PathBuf },
    /// Vocabulary as CSV.
    VocabCsv { output: PathBuf },
    /// Readwise-compatible CSV.
    Readwise { output: PathBuf },
}

#[derive(Subcommand)]
enum DictCommand {
    /// Convert Open English WordNet (WN-LMF XML, optionally .gz).
    BuildWordnet { input: PathBuf, output: PathBuf },
    /// Convert a StarDict dictionary (path to its .ifo file).
    BuildStardict { ifo: PathBuf, output: PathBuf },
    /// Convert a DictFile (.df, .df.bz2), e.g. reader.dict's Wiktionary extracts.
    BuildDictfile {
        input: PathBuf,
        output: PathBuf,
        #[arg(long, default_value = "English Wiktionary")]
        name: String,
        #[arg(long, default_value = "en")]
        language: String,
        #[arg(
            long,
            default_value = "Wiktionary contributors, via reader.dict (CC BY-SA 4.0)"
        )]
        source: String,
    },
    /// Convert a kaikki.org Wiktionary extract (.jsonl or .jsonl.gz).
    BuildKaikki {
        input: PathBuf,
        output: PathBuf,
        #[arg(long, default_value = "Wiktionary")]
        name: String,
    },
    /// Look words up in a dictionary database.
    Lookup {
        dictionary: PathBuf,
        words: Vec<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.library.is_none()
        && let Some(old) = hoard_core::migrate_from_kollate()?
    {
        eprintln!("Moved Kollate's library from {}", old.display());
    }
    let library_path = match cli.library {
        Some(path) => path,
        None => hoard_core::current_library()?,
    };
    match cli.command {
        Command::Inspect { path, json } => inspect(path, json),
        Command::Report { path, output } => report(&path, output.as_deref()),
        Command::Import { path, dry_run } => import(&path, &library_path, dry_run),
        Command::Library => library(&library_path),
        Command::Position { book, at, other } => position(&book, &at, other.as_deref()),
        Command::SyncPositions {
            mount,
            foliate,
            yes,
        } => sync_positions(&mount, foliate, yes, &library_path),
        Command::SyncHighlights {
            mount,
            foliate,
            yes,
        } => sync_highlights(&mount, foliate, yes, &library_path),
        Command::Send {
            mount,
            search,
            books,
            yes,
            replace,
        } => send(
            &library_path,
            &mount,
            search.as_deref(),
            &books,
            yes,
            replace,
        ),
        Command::Search { words, limit } => search(&library_path, &words.join(" "), limit),
        Command::ImportCalibre { path, link } => import_calibre(&library_path, &path, link),
        Command::Add { paths, link } => add(&library_path, &paths, link),
        Command::Models { action } => models(&library_path, action),
        Command::Transcribe { model, cpu } => transcribe(&library_path, model.as_deref(), cpu),
        Command::Dict(cmd) => dict(cmd),
        Command::Export {
            format,
            archived,
            known,
        } => {
            use hoard_core::export::{self, ExportOptions};
            let lib = Library::open(&library_path)?;
            let opts = ExportOptions {
                include_archived: archived,
                include_known_words: known,
                everything: false,
            };
            match format {
                ExportFormat::Obsidian { folder } => {
                    let s = export::sync_obsidian(&lib, &folder, opts)?;
                    println!(
                        "{} notes written, {} unchanged, {} images copied",
                        s.notes_written, s.notes_unchanged, s.attachments_copied
                    );
                }
                ExportFormat::Anki { output, highlights } => {
                    let s = export::export_anki(&lib, &output, opts, highlights)?;
                    println!(
                        "{} words, {} highlights, {} cards",
                        s.words, s.highlights, s.cards
                    );
                }
                ExportFormat::Json { output } => {
                    println!("{} books", export::export_json(&lib, &output)?)
                }
                ExportFormat::Csv { output } => println!(
                    "{} rows",
                    export::export_highlights_csv(&lib, &output, opts)?
                ),
                ExportFormat::VocabCsv { output } => {
                    println!("{} rows", export::export_vocab_csv(&lib, &output, opts)?)
                }
                ExportFormat::Readwise { output } => {
                    println!("{} rows", export::export_readwise_csv(&lib, &output, opts)?)
                }
            }
            Ok(())
        }
        Command::Contexts { mount } => {
            let snapshot = KoboDb::open_copy(&find_kobo_db(&mount)?)?.snapshot()?;
            for wc in hoard_core::kobo::epub::find_word_contexts(&mount, &snapshot, 3) {
                println!("{}", wc.word);
                for c in &wc.contexts {
                    println!("  [ch {}] {}", c.chapter, c.sentence);
                }
            }
            Ok(())
        }
    }
}

fn dict(cmd: DictCommand) -> Result<()> {
    use hoard_core::dict;
    let started = std::time::Instant::now();
    let built = match cmd {
        DictCommand::BuildWordnet { input, output } => {
            dict::build_from_wordnet_lmf(&input, &output)?
        }
        DictCommand::BuildStardict { ifo, output } => dict::build_from_stardict(&ifo, &output)?,
        DictCommand::BuildKaikki {
            input,
            output,
            name,
        } => dict::build_from_kaikki(&input, &output, &name)?,
        DictCommand::BuildDictfile {
            input,
            output,
            name,
            language,
            source,
        } => dict::build_from_dictfile(&input, &output, &name, Some(&language), &source)?,
        DictCommand::Lookup { dictionary, words } => {
            let d = dict::Dictionary::open(&dictionary)?;
            for word in words {
                match d.lookup(&word)? {
                    Some(def) => println!(
                        "{word} → {}\n  {}",
                        def.headword,
                        def.to_text(3).replace('\n', "\n  ")
                    ),
                    None => println!("{word} → (not found)"),
                }
            }
            return Ok(());
        }
    };
    println!(
        "Wrote {built} senses in {:.1}s",
        started.elapsed().as_secs_f32()
    );
    Ok(())
}

/// Kobo database versions other than the tested ones are read anyway, with a
/// note on stderr.
fn warn_if_untested(snapshot: &KoboSnapshot) {
    if !is_tested_db_version(snapshot.db_version) {
        eprintln!(
            "warning: Kobo database version {} hasn't been tested with Word Hoard yet. \
             Please check the results, and report problems (or success) at {ISSUES_URL}",
            snapshot.db_version
        );
    }
}

const ISSUES_URL: &str = "https://github.com/andrew-lawlor/word-hoard/issues";

fn foliate_dirs_or(foliate: Option<PathBuf>) -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    match foliate {
        Some(dir) => vec![dir],
        None => hoard_core::foliate::data_dirs(&home)
            .into_iter()
            .map(|(d, _)| d)
            .collect(),
    }
}

fn sync_highlights(
    mount: &Path,
    foliate: Option<PathBuf>,
    yes: bool,
    library_path: &Path,
) -> Result<()> {
    let dirs = foliate_dirs_or(foliate);
    if dirs.is_empty() {
        println!("Foliate isn't installed here.");
        return Ok(());
    }
    let lib = Library::open(library_path)?;
    let backups = hoard_core::local_dir().join("backups/kobo");
    for dir in dirs {
        let s = lib.sync_highlights(mount, &backups, &dir, !yes)?;
        if s.is_empty() {
            println!("Highlights are in step.");
            continue;
        }
        println!(
            "{} to the Kobo, {} to Foliate, {} edited, {} deleted, in: {}",
            s.to_kobo,
            s.to_foliate,
            s.edited,
            s.deleted,
            s.books.join("; ")
        );
        if !yes {
            println!("Nothing was written. Run again with --yes to sync.");
        } else if let Some(backup) = &s.backup {
            println!("Kobo database backed up to {}", backup.display());
        }
    }
    Ok(())
}

fn sync_positions(
    mount: &Path,
    foliate: Option<PathBuf>,
    yes: bool,
    library_path: &Path,
) -> Result<()> {
    use hoard_core::store::positions::Reader;
    let dirs = foliate_dirs_or(foliate);
    if dirs.is_empty() {
        println!("Foliate isn't installed here.");
        return Ok(());
    }
    let lib = Library::open(library_path)?;
    let backups = hoard_core::local_dir().join("backups/kobo");
    for dir in dirs {
        let s = lib.sync_positions(mount, &backups, &dir, !yes)?;
        for m in &s.moves {
            let to = match m.to {
                Reader::Kobo => "Kobo",
                Reader::Foliate => "Foliate",
            };
            println!(
                "{}: {to} → {:.0}% \"{}…\"",
                m.title,
                m.fraction * 100.0,
                m.text
            );
        }
        for title in &s.different_text {
            println!("{title}: the Kobo's copy and the library's differ; not synced");
        }
        if s.moves.is_empty() {
            println!("Everything is in step.");
        } else if !yes {
            println!("Nothing was written. Run again with --yes to sync.");
        } else if let Some(backup) = &s.backup {
            println!("Kobo database backed up to {}", backup.display());
        }
    }
    Ok(())
}

fn position(book: &Path, at: &str, other: Option<&Path>) -> Result<()> {
    use hoard_core::position::BookText;
    let text = BookText::open(book)?;
    // A highlight: a range CFI, or a Kobo `chapter#span:offset-span:offset`.
    let range = if at.starts_with("epubcfi(") && at.matches(',').count() == 2 {
        text.range_from_cfi(at)
    } else if let Some((chapter, points)) = at.split_once('#')
        && let Some((a, b)) = points.split_once('-')
    {
        let point = |p: &str| {
            let (span, offset) = p.split_once(':')?;
            text.from_kobo_point(chapter, span, offset.parse().ok()?)
        };
        point(a).zip(point(b))
    } else {
        None
    };
    if let Some((start, end)) = range {
        let show = |t: &BookText, label: &str| {
            println!(
                "{label}: chapter {} (spine), {}–{}",
                start.spine, start.offset, end.offset
            );
            println!("  \"{}\"", t.text_between(start, end));
            println!(
                "  CFI:  {}",
                t.range_to_cfi(start, end).unwrap_or_else(|| "-".into())
            );
            match (t.to_kobo_point(start, false), t.to_kobo_point(end, true)) {
                (Some((a, ao)), Some((b, bo))) => println!(
                    "  Kobo: {}#{a}:{ao}-{b}:{bo} ({:.3} into the chapter)",
                    t.chapter_path(start.spine).unwrap_or("?"),
                    t.chapter_fraction(start)
                ),
                _ => println!("  Kobo: - (no koboSpans)"),
            }
        };
        show(&text, &book.display().to_string());
        if let Some(other) = other {
            let o = BookText::open(other)?;
            println!(
                "Same text: {}",
                if text.same_text(&o) { "yes" } else { "NO" }
            );
            show(&o, &other.display().to_string());
        }
        return Ok(());
    }
    let spot = if at.starts_with("epubcfi(") {
        text.from_cfi(at)
    } else {
        text.from_kobo(at)
    };
    let Some(spot) = spot else {
        println!("Not found in {}.", book.display());
        return Ok(());
    };
    let show = |t: &BookText, label: &str| {
        println!(
            "{label}: chapter {} (spine), {} in",
            spot.spine, spot.offset
        );
        println!("  {:.1}% through", t.fraction(spot) * 100.0);
        println!("  \"{}…\"", t.text_at(spot, 80));
        println!("  CFI:  {}", t.to_cfi(spot).unwrap_or_else(|| "-".into()));
        println!(
            "  Kobo: {}",
            t.to_kobo(spot).unwrap_or_else(|| "- (no koboSpans)".into())
        );
    };
    show(&text, &book.display().to_string());
    if let Some(other) = other {
        let o = BookText::open(other)?;
        println!(
            "Same text: {}",
            if text.same_text(&o) { "yes" } else { "NO" }
        );
        show(&o, &other.display().to_string());
    }
    Ok(())
}

fn import(path: &Path, library_path: &Path, dry_run: bool) -> Result<()> {
    let device = DeviceInfo::identify(path)?;
    let snapshot = read_kobo(path)?;
    let mut lib = Library::open(library_path)?;
    let s = lib.import(&snapshot, &device, dry_run)?;
    // From a mounted Kobo, also what the app copies: covers, markup images,
    // and the book text vocabulary and markups are resolved against.
    if !dry_run && path.is_dir() {
        use hoard_core::kobo::assets::copy_assets;
        use hoard_core::kobo::epub::{find_word_contexts, markup_contexts};
        if let Some(dir) = lib.assets_dir() {
            lib.attach_assets(&device, &copy_assets(path, &snapshot, &dir)?)?;
        }
        lib.set_word_contexts(&device, &find_word_contexts(path, &snapshot, 5))?;
        lib.set_markup_contexts(&device, &markup_contexts(path, &snapshot))?;
        if path.join(".kobo").is_dir() {
            lib.forget_missing_copies(path)?;
        }
    }
    println!(
        "{} from {}{}",
        if dry_run { "Would import" } else { "Imported" },
        device.serial,
        if dry_run { " (dry run)" } else { "" }
    );
    println!("  books:        {} new", s.books_new);
    println!(
        "  annotations:  {} new, {} updated, {} unchanged, {} removed on device ({} moved to Trash), {} restored, {} skipped",
        s.annotations_new,
        s.annotations_updated,
        s.annotations_unchanged,
        s.annotations_removed,
        s.annotations_trashed,
        s.annotations_restored,
        s.annotations_skipped
    );
    println!(
        "  vocab:        {} new words, {} new sightings",
        s.words_new, s.word_sightings_new
    );
    Ok(())
}

#[derive(Subcommand)]
enum ModelsAction {
    /// Add downloaded model files (or folders holding them). Each is checked.
    Add { files: Vec<PathBuf> },
    /// Delete a model's files.
    Remove { id: String },
}

fn models_dir(lib: &Library) -> Result<PathBuf> {
    let _ = lib;
    Ok(hoard_core::local_dir().join("models"))
}

fn models(library_path: &Path, action: Option<ModelsAction>) -> Result<()> {
    use hoard_transcribe::{Role, catalog};
    let dir = models_dir(&Library::open(library_path)?)?;
    match action {
        None => {
            let installed = hoard_transcribe::installed(&dir);
            for m in catalog() {
                let have = installed.iter().any(|i| i.model.id == m.id);
                println!(
                    "{} {:<12} {:<12} {:.1} GB{}  {}",
                    if have { "✓" } else { " " },
                    m.id,
                    m.name,
                    m.size() as f64 / 1e9,
                    if m.recommended { " (recommended)" } else { "" },
                    m.summary
                );
                if !have {
                    for role in [Role::Model, Role::Vision] {
                        println!("      {}", m.file(role).url);
                    }
                }
            }
        }
        Some(ModelsAction::Add { files }) => {
            let added = hoard_transcribe::add(&dir, &files)?;
            for m in added.complete {
                println!("Added {}", m.name);
            }
            for (m, role) in added.waiting {
                println!("{} still needs {}", m.name, m.file(role).name);
            }
            for (f, file, size) in added.incomplete {
                println!(
                    "Not finished downloading ({:.1} of {:.1} GB): {}",
                    size as f64 / 1e9,
                    file.size as f64 / 1e9,
                    f.display()
                );
            }
            for f in added.unknown {
                println!("Not a known model file (or damaged): {}", f.display());
            }
        }
        Some(ModelsAction::Remove { id }) => {
            let m = catalog()
                .iter()
                .find(|m| m.id == id)
                .ok_or_else(|| anyhow::anyhow!("unknown model {id}"))?;
            hoard_transcribe::remove(&dir, m)?;
            println!("Removed {}", m.name);
        }
    }
    Ok(())
}

fn transcribe(library_path: &Path, model: Option<&str>, cpu: bool) -> Result<()> {
    let mut lib = Library::open(library_path)?;
    let preferred = model
        .map(str::to_owned)
        .or(lib.setting("transcribe_model")?);
    let installed = hoard_transcribe::installed(&models_dir(&lib)?);
    let Some(chosen) = hoard_transcribe::choose(&installed, preferred.as_deref()) else {
        anyhow::bail!("no handwriting model installed; see `word-hoard-cli models`");
    };
    let jobs = lib.pending_transcriptions(chosen.model.id)?;
    if jobs.is_empty() {
        println!("Every markup is transcribed with {}.", chosen.model.name);
        return Ok(());
    }
    // Dictionaries tell misread names apart from real words (SPEC §8a).
    let dicts = hoard_core::dict::open_all(&hoard_core::dict::search_dirs(Some(
        &hoard_core::local_dir(),
    )));
    let known = |w: &str| dicts.iter().any(|d| d.lookup(w).ok().flatten().is_some());
    let known: Option<&dyn Fn(&str) -> bool> = (!dicts.is_empty()).then_some(&known);
    let started = std::time::Instant::now();
    let mut reader = chosen.load(!cpu)?;
    println!(
        "{} loaded in {:.1}s",
        chosen.model.name,
        started.elapsed().as_secs_f32()
    );
    let mut glossed = 0;
    for job in &jobs {
        let t0 = std::time::Instant::now();
        let t = job.run(&mut reader, known)?;
        let circled = lib.save_transcription(job, &t, chosen.model.id)?;
        glossed += circled;
        println!(
            "#{} ({:.1}s)",
            job.annotation_id,
            t0.elapsed().as_secs_f32()
        );
        if let Some(text) = &t.text {
            let label = if job.page { "  page: " } else { "  marks:" };
            println!("{label} {}", text.replace('\n', "\n         "));
        }
        if let Some(note) = &t.note {
            println!("  notes: {}", note.replace('\n', "\n         "));
        }
    }
    if glossed > 0 {
        lib.enrich_definitions(&dicts)?;
        println!("Added {glossed} circled word(s) to Vocabulary");
    }
    Ok(())
}

fn library(library_path: &Path) -> Result<()> {
    let lib = Library::open(library_path)?;
    let c = lib.counts()?;
    println!(
        "{} · {} books · {} annotations ({} removed on device) · {} words\n",
        library_path.display(),
        c.books,
        c.annotations,
        c.removed_on_device,
        c.vocab
    );
    for b in lib.books()? {
        let files = lib.book_files(b.id)?.len();
        println!(
            "{:>4} annotations {:>3} words {:>2} files  {} — {}",
            b.annotation_count,
            b.vocab_count,
            files,
            b.title,
            b.author.as_deref().unwrap_or("Unknown")
        );
    }
    Ok(())
}

fn add(library_path: &Path, paths: &[PathBuf], link: bool) -> Result<()> {
    use hoard_core::store::{AddMode, AddOutcome};
    let lib = Library::open(library_path)?;
    println!("Books folder: {}", lib.books_root()?.display());
    let mut files = Vec::new();
    for path in paths {
        collect_epubs(path, &mut files)?;
    }
    let mode = if link { AddMode::Link } else { AddMode::Copy };
    let (mut new, mut attached, mut known, mut failed) = (0, 0, 0, 0);
    for file in &files {
        match lib.add_file(file, mode) {
            Ok(added) => {
                let what = match added.outcome {
                    AddOutcome::NewBook => {
                        new += 1;
                        "added"
                    }
                    AddOutcome::AttachedToBook => {
                        attached += 1;
                        "added to a book already in the library"
                    }
                    AddOutcome::AlreadyInLibrary => {
                        known += 1;
                        "already in the library"
                    }
                };
                println!("{what}: {}", added.path.display());
            }
            Err(err) => {
                failed += 1;
                eprintln!("couldn't add {}: {err}", file.display());
            }
        }
    }
    println!(
        "\n{new} new books, {attached} files for books already in the library, \
         {known} already there, {failed} failed"
    );
    Ok(())
}

fn send(
    library_path: &Path,
    mount: &Path,
    search: Option<&str>,
    ids: &[i64],
    yes: bool,
    replace: bool,
) -> Result<()> {
    use hoard_core::kobo::writer::DeviceWriter;
    use hoard_core::store::BookSort;
    use hoard_core::store::send::SendAction;
    let lib = Library::open(library_path)?;
    let mut book_ids = ids.to_vec();
    if let Some(q) = search {
        book_ids.extend(
            lib.library_books(BookSort::Title, Some(q))?
                .into_iter()
                .map(|b| b.id),
        );
    }
    if book_ids.is_empty() {
        anyhow::bail!("choose books with --search or --book");
    }
    let plan = lib.plan_send_with(mount, &book_ids, replace)?;
    for item in &plan.items {
        let how = match (item.action, item.replace) {
            (SendAction::Convert, false) => "convert and send",
            (SendAction::Copy, false) => "send",
            (SendAction::Convert, true) => "convert and replace",
            (SendAction::Copy, true) => "replace",
        };
        println!("{how}: {} → {}", item.title, item.dest.display());
    }
    for s in &plan.skipped {
        println!("skip: {} ({})", s.title, s.reason);
    }
    println!(
        "\n{} books to send ({:.1} MB), {} skipped",
        plan.items.len(),
        plan.total_size() as f64 / 1e6,
        plan.skipped.len()
    );
    if plan.items.is_empty() {
        return Ok(());
    }
    if !yes {
        println!("Nothing was written. Run again with --yes to send them.");
        return Ok(());
    }
    let backups = hoard_core::local_dir().join("backups/kobo");
    let writer = DeviceWriter::open(mount, &backups)?;
    println!(
        "Backed up the Kobo's database to {}",
        writer.backup().display()
    );
    let stats = lib.apply_send(&writer, &plan, |done, total| {
        eprint!("\r{done} of {total}");
    })?;
    eprintln!();
    for (title, why) in &stats.failed {
        eprintln!("couldn't send {title}: {why}");
    }
    println!(
        "Sent {} books ({} converted). Eject the Kobo to have it add them.",
        stats.sent, stats.converted
    );
    Ok(())
}

fn search(library_path: &Path, text: &str, limit: usize) -> Result<()> {
    let lib = Library::open(library_path)?;
    let results = lib.search(text, limit)?;
    if results.books.is_empty() && results.annotations.is_empty() {
        println!("Nothing matches “{text}”.");
        return Ok(());
    }
    if !results.books.is_empty() {
        println!("Books");
        for b in &results.books {
            match &b.author {
                Some(author) => println!("  {} — {author}", b.title),
                None => println!("  {}", b.title),
            }
        }
    }
    if !results.annotations.is_empty() {
        println!(
            "{}Highlights",
            if results.books.is_empty() { "" } else { "\n" }
        );
        for a in &results.annotations {
            let place = match &a.chapter {
                Some(chapter) => format!("{} · {chapter}", a.book_title),
                None => a.book_title.clone(),
            };
            println!("  {}\n    {place}", a.snippet.replace('\n', " "));
        }
    }
    Ok(())
}

fn import_calibre(library_path: &Path, calibre: &Path, link: bool) -> Result<()> {
    use hoard_core::store::AddMode;
    let lib = Library::open(library_path)?;
    println!("Books folder: {}", lib.books_root()?.display());
    let mode = if link { AddMode::Link } else { AddMode::Copy };
    let started = std::time::Instant::now();
    let stats = lib.import_calibre(calibre, mode, |done, total| {
        if done % 100 == 0 || done == total {
            eprintln!("{done} of {total} books");
        }
    })?;
    println!(
        "{} new books, {} matched books already in the library, {} files added, \
         {} files already there, {} files missing from Calibre's folder, {} books without files ({:.1} s)",
        stats.books_new,
        stats.books_matched,
        stats.files_added,
        stats.files_already,
        stats.files_missing,
        stats.books_without_files,
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// `path` itself if it's a file, else every .epub under it, sorted.
fn collect_epubs(path: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if !path.is_dir() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(path)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            collect_epubs(&entry, out)?;
        } else if entry
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("epub"))
        {
            out.push(entry);
        }
    }
    Ok(())
}

/// Prints a Kobo's schema (no rows, no serial number).
fn report(path: &Path, output: Option<&Path>) -> Result<()> {
    let db = KoboDb::open_copy(&find_kobo_db(path)?)?;
    let text = db.schema_report(DeviceInfo::read(path).as_ref())?;
    match output {
        Some(file) => {
            hoard_core::kobo::ensure_not_on_kobo(file)?;
            std::fs::write(file, text)?;
        }
        None => print!("{text}"),
    }
    Ok(())
}

/// Reads a Kobo: its database and, when mounted, its notebooks and
/// KOReader's highlights and words.
fn read_kobo(path: &Path) -> Result<KoboSnapshot> {
    let mut snapshot = KoboDb::open_copy(&find_kobo_db(path)?)?.snapshot()?;
    warn_if_untested(&snapshot);
    if path.is_dir() {
        hoard_core::kobo::notebook::add_notebook_pages(path, &mut snapshot);
        for (volume_id, why) in &snapshot.unread_notebooks {
            eprintln!("warning: couldn't read notebook {volume_id}: {why}");
        }
        hoard_core::koreader::add_koreader(path, &mut snapshot);
        for (file, why) in &snapshot.koreader_unread {
            eprintln!("warning: couldn't read KOReader's {file}: {why}");
        }
    }
    Ok(snapshot)
}

fn inspect(path: PathBuf, json: bool) -> Result<()> {
    let snapshot = read_kobo(&path)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&snapshot)?);
        return Ok(());
    }

    if let Some(info) = DeviceInfo::read(&path) {
        println!(
            "Device {} (firmware {})",
            info.serial,
            info.firmware.as_deref().unwrap_or("?")
        );
    }
    println!(
        "DbVersion {} · {} annotations ({} hidden skipped) · {} vocab words · {} books\n",
        snapshot.db_version,
        snapshot.bookmarks.len(),
        snapshot.hidden_count,
        snapshot.words.len(),
        snapshot.books.len()
    );

    for book in &snapshot.books {
        println!(
            "━━ {} — {}",
            book.title,
            book.author.as_deref().unwrap_or("Unknown")
        );
        let mut chapter = None;
        for b in snapshot
            .bookmarks
            .iter()
            .filter(|b| b.volume_id == book.volume_id)
        {
            if b.chapter_title != chapter {
                chapter = b.chapter_title.clone();
                println!("  § {}", chapter.as_deref().unwrap_or("(unknown chapter)"));
            }
            let body = match b.kind {
                AnnotationKind::Markup => "[stylus markup]".to_owned(),
                AnnotationKind::Page => format!(
                    "[notebook page, {} strokes]",
                    snapshot
                        .notebook_ink
                        .get(&b.bookmark_id)
                        .map_or(0, |p| p.strokes.len())
                ),
                _ => b.text.clone().unwrap_or_default().replace('\n', " / "),
            };
            println!(
                "    [{:<9} {:>6}] {}",
                format!("{:?}", b.kind).to_lowercase(),
                b.color,
                body
            );
            if let Some(note) = &b.note {
                println!("      ✎ {note}");
            }
        }
        let words: Vec<_> = snapshot
            .words
            .iter()
            .filter(|w| w.volume_id.as_deref() == Some(&book.volume_id))
            .map(|w| w.word.as_str())
            .collect();
        if !words.is_empty() {
            println!("  Vocab: {}", words.join(", "));
        }
        println!();
    }
    Ok(())
}
