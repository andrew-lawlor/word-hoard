//! The only code in Word Hoard that writes to a Kobo (Word Hoard SPEC,
//! "Writing to the device"). Everything else goes through
//! [`super::ensure_not_on_kobo`], which refuses any path on a device.
//!
//! A [`DeviceWriter`] exists only while a change the user approved (sending
//! books, keeping sideloaded books' details in step, or syncing the reading
//! position and highlights with Foliate) is being applied. Opening one backs
//! up the Kobo's database first. It can copy a book file into the Kobo's
//! storage (replacing a book file only when asked), clear the covers the
//! Kobo saved for that book, write sideloaded books' details (title,
//! authors, series, description, publisher) and where they're open into the
//! database's `content` table, add, edit and delete highlights and notes in
//! sideloaded books (`Bookmark` rows), and remove sideloaded books the user
//! chose (their files and their records, keeping highlights), on a verified
//! database version; nothing else: no other database writes (the Kobo
//! indexes new books itself when it's ejected), no other deletes, nothing
//! else under `.kobo` or other hidden folders.

use std::io::Write;
use std::path::{Component, Path, PathBuf};

use chrono::Utc;

use super::device::{DB_RELATIVE_PATH, DeviceInfo, is_kobo_mount};
use crate::{Error, Result};

/// Where a sideloaded book is open on the Kobo.
#[derive(Debug, Clone)]
pub struct KoboPosition {
    /// The book's `ContentID` (`file:///mnt/onboard/…`).
    pub content_id: String,
    /// `chapter.xhtml#kobo.P.S`, as in `ChapterIDBookmarked`.
    pub location: String,
    pub percent_read: i64,
    pub read_at: chrono::DateTime<chrono::Utc>,
}

/// A highlight to add to a sideloaded book on the Kobo.
#[derive(Debug, Clone)]
pub struct KoboHighlight {
    pub bookmark_id: String,
    /// The book's `ContentID` (`file:///mnt/onboard/…`).
    pub volume_id: String,
    /// The chapter's zip path in the book (`OEBPS/ch1.xhtml`).
    pub chapter: String,
    /// The `koboSpan` IDs (`kobo.2.7`) and UTF-16 offsets into them.
    pub start_span: String,
    pub start_offset: usize,
    pub end_span: String,
    pub end_offset: usize,
    pub text: String,
    pub note: Option<String>,
    /// `Bookmark.Color` (see [`crate::color::kobo_color`]).
    pub color: i64,
    /// How far into the chapter it starts, 0.0–1.0.
    pub chapter_progress: f64,
    pub created: chrono::DateTime<Utc>,
    pub modified: chrono::DateTime<Utc>,
}

/// A change to the Kobo's highlights (see [`DeviceWriter::change_highlights`]).
#[derive(Debug, Clone)]
pub enum HighlightChange {
    Add(KoboHighlight),
    /// A new note (`None`: just a highlight) and colour.
    Edit {
        bookmark_id: String,
        note: Option<String>,
        color: i64,
        modified: chrono::DateTime<Utc>,
    },
    Delete(String),
}

impl HighlightChange {
    pub fn bookmark_id(&self) -> &str {
        match self {
            Self::Add(h) => &h.bookmark_id,
            Self::Edit { bookmark_id, .. } | Self::Delete(bookmark_id) => bookmark_id,
        }
    }
}

/// The `ContentID` the Kobo gave the chapter at zip path `chapter` of the
/// book `volume_id` (`<book>!<folder>!<file>`), if it has recorded it.
fn chapter_content_id(
    conn: &rusqlite::Connection,
    volume_id: &str,
    chapter: &str,
) -> Result<Option<String>> {
    let book = volume_id.strip_prefix("file://").unwrap_or(volume_id);
    let mut stmt =
        conn.prepare("SELECT ContentID FROM content WHERE ContentType = 9 AND BookID = ?1")?;
    let ids = stmt
        .query_map([volume_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let chapter = chapter.trim_start_matches('/');
    Ok(ids.into_iter().find(|id| {
        let rest = id
            .strip_prefix(volume_id)
            .or_else(|| id.strip_prefix(book))
            .and_then(|r| r.strip_prefix('!'));
        rest.is_some_and(|r| r.replace('!', "/").trim_start_matches('/') == chapter)
    }))
}

pub struct DeviceWriter {
    mount: PathBuf,
    info: DeviceInfo,
    backup: PathBuf,
}

/// Whether `/proc/self/mounts` lists `mount` as read-only. Unknown mounts
/// (not in the table, such as a folder used in tests) count as writable.
fn mounted_read_only(mount: &Path) -> bool {
    let Ok(mounts) = std::fs::read_to_string("/proc/self/mounts") else {
        return false;
    };
    let target = mount.canonicalize().unwrap_or_else(|_| mount.to_path_buf());
    mounts.lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        fields.len() >= 4
            && Path::new(&super::device::unescape_mount(fields[1])) == target
            && fields[3].split(',').any(|o| o == "ro")
    })
}

impl DeviceWriter {
    /// Opens the Kobo mounted at `mount` for writing, after copying its
    /// database (and WAL, if any) to `backups/<serial>/<time>/`.
    pub fn open(mount: &Path, backups: &Path) -> Result<Self> {
        if !is_kobo_mount(mount) {
            return Err(Error::NotAKobo(mount.to_path_buf()));
        }
        if mounted_read_only(mount) {
            return Err(Error::ReadOnlyKobo(mount.to_path_buf()));
        }
        let info = DeviceInfo::identify(mount)?;
        let serial: String = info
            .serial
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let backup = backups
            .join(serial)
            .join(Utc::now().format("%Y-%m-%dT%H-%M-%S").to_string());
        super::ensure_not_on_kobo(&backup)?;
        std::fs::create_dir_all(&backup)?;
        let db = mount.join(DB_RELATIVE_PATH);
        std::fs::copy(&db, backup.join("KoboReader.sqlite"))?;
        let wal = db.with_extension("sqlite-wal");
        if wal.is_file() {
            std::fs::copy(&wal, backup.join("KoboReader.sqlite-wal"))?;
        }
        Ok(Self {
            mount: mount.to_path_buf(),
            info,
            backup,
        })
    }

    pub fn device(&self) -> &DeviceInfo {
        &self.info
    }

    /// Where the database was backed up to.
    pub fn backup(&self) -> &Path {
        &self.backup
    }

    /// The Kobo's own name for a file at `relative`, as its database and
    /// Word Hoard's `book_source` record it.
    pub fn volume_id(relative: &Path) -> String {
        format!("file:///mnt/onboard/{}", relative.to_string_lossy())
    }

    /// The Kobo's `ImageId` for a sideloaded book: its `ContentID` with
    /// `/`, spaces, `:` and `.` turned into `_` (as Calibre computes it).
    pub fn image_id(relative: &Path) -> String {
        Self::volume_id(relative).replace(['/', ' ', ':', '.'], "_")
    }

    /// Deletes the covers the Kobo saved for the book at `relative`
    /// (`.kobo-images/<a>/<b>/<ImageId> - *.parsed`), so a book sent again to
    /// the same path gets its new cover instead of the one saved for the old
    /// copy. Only those files are touched. Returns how many were deleted.
    pub fn forget_cover(&self, relative: &Path) -> Result<usize> {
        let relative = check_relative(relative)?;
        let image_id = Self::image_id(relative);
        let h = super::assets::qhash(&image_id);
        let dir = self
            .mount
            .join(".kobo-images")
            .join((h & 0xff).to_string())
            .join(((h & 0xff00) >> 8).to_string());
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Ok(0);
        };
        let prefix = format!("{image_id} - ");
        let mut deleted = 0;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) && name.ends_with(".parsed") && entry.path().is_file() {
                std::fs::remove_file(entry.path())?;
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    /// Writes sideloaded books' details into the Kobo's database (see
    /// [`super::details`]), in one transaction, after the backup this writer
    /// made when it opened. Only `content` rows of sideloaded books, only the
    /// fields given, and only on a database version verified on a real
    /// device. Returns how many books changed.
    pub fn update_details(&self, updates: &[super::details::KoboDetails]) -> Result<usize> {
        let mut conn =
            rusqlite::Connection::open(self.mount.join(super::device::DB_RELATIVE_PATH))?;
        let version = super::details::db_version(&conn)?.unwrap_or(0);
        if !super::model::is_tested_db_version(version) {
            return Err(Error::UntestedKoboDb(version));
        }
        super::details::write(&mut conn, updates)
    }

    /// Sets where sideloaded books are open on the Kobo (see
    /// [`KoboPosition`]), in one transaction, after the backup this writer
    /// made when it opened; verified database versions only. Only the
    /// position, percent read, when last read, and that the book has been
    /// opened. Returns how many books changed.
    pub fn set_positions(&self, positions: &[KoboPosition]) -> Result<usize> {
        let mut conn =
            rusqlite::Connection::open(self.mount.join(super::device::DB_RELATIVE_PATH))?;
        let version = super::details::db_version(&conn)?.unwrap_or(0);
        if !super::model::is_tested_db_version(version) {
            return Err(Error::UntestedKoboDb(version));
        }
        let tx = conn.transaction()?;
        let mut changed = 0;
        for p in positions {
            changed += tx.execute(
                "UPDATE content SET ChapterIDBookmarked = ?2, ___PercentRead = ?3,
                    DateLastRead = ?4, FirstTimeReading = 'false',
                    ReadStatus = CASE WHEN ReadStatus = 0 THEN 1 ELSE ReadStatus END
                 WHERE ContentID = ?1 AND ContentType = 6 AND ContentID LIKE 'file:///mnt/onboard/%'",
                rusqlite::params![
                    p.content_id,
                    p.location,
                    p.percent_read,
                    p.read_at.format("%Y-%m-%dT%H:%M:%SZ").to_string()
                ],
            )?;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Adds, edits and deletes highlights in sideloaded books (rows of the
    /// `Bookmark` table, highlights and notes only), in one transaction,
    /// after the backup this writer made when it opened; verified database
    /// versions only. A new highlight goes into the chapter the Kobo
    /// recorded for its file; one whose chapter it hasn't recorded is
    /// skipped. Returns the IDs of the highlights it changed.
    pub fn change_highlights(&self, changes: &[HighlightChange]) -> Result<Vec<String>> {
        let mut conn =
            rusqlite::Connection::open(self.mount.join(super::device::DB_RELATIVE_PATH))?;
        let version = super::details::db_version(&conn)?.unwrap_or(0);
        if !super::model::is_tested_db_version(version) {
            return Err(Error::UntestedKoboDb(version));
        }
        let has_color = conn
            .prepare("SELECT 1 FROM pragma_table_info('Bookmark') WHERE name = 'Color'")?
            .exists([])?;
        let tx = conn.transaction()?;
        let mut changed = Vec::new();
        let kobo_date = |t: &chrono::DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let sideloaded = "file:///mnt/onboard/%";
        for change in changes {
            let n = match change {
                HighlightChange::Add(h) => {
                    if !h.volume_id.starts_with("file:///mnt/onboard/") {
                        continue;
                    }
                    let Some(chapter_id) = chapter_content_id(&tx, &h.volume_id, &h.chapter)?
                    else {
                        continue;
                    };
                    let span = |id: &str| format!("span#{}", id.replace('.', "\\."));
                    tx.execute(
                        "INSERT INTO Bookmark (BookmarkID, VolumeID, ContentID, StartContainerPath,
                            StartContainerChildIndex, StartOffset, EndContainerPath,
                            EndContainerChildIndex, EndOffset, Text, Annotation, DateCreated,
                            ChapterProgress, Hidden, Version, DateModified, Creator, UUID, UserID,
                            SyncTime, Published, ContextString, Type)
                         VALUES (?1, ?2, ?3, ?4, -99, ?5, ?6, -99, ?7, ?8, ?9, ?10, ?11, 'false', '',
                            ?12, '', '', '', '', 'false', '', ?13)",
                        rusqlite::params![
                            h.bookmark_id,
                            h.volume_id,
                            chapter_id,
                            span(&h.start_span),
                            h.start_offset as i64,
                            span(&h.end_span),
                            h.end_offset as i64,
                            h.text,
                            h.note.clone().unwrap_or_default(),
                            h.created.format("%Y-%m-%dT%H:%M:%S%.3f").to_string(),
                            h.chapter_progress,
                            kobo_date(&h.modified),
                            if h.note.is_some() { "note" } else { "highlight" },
                        ],
                    )?;
                    if has_color {
                        tx.execute(
                            "UPDATE Bookmark SET Color = ?2 WHERE BookmarkID = ?1",
                            rusqlite::params![h.bookmark_id, h.color],
                        )?;
                    }
                    1
                }
                HighlightChange::Edit {
                    bookmark_id,
                    note,
                    color,
                    modified,
                } => {
                    let n = tx.execute(
                        "UPDATE Bookmark SET Annotation = ?2, DateModified = ?3,
                            Type = CASE WHEN ?4 THEN 'note' ELSE 'highlight' END
                         WHERE BookmarkID = ?1 AND Type IN ('highlight', 'note')
                           AND VolumeID LIKE ?5",
                        rusqlite::params![
                            bookmark_id,
                            note.clone().unwrap_or_default(),
                            kobo_date(modified),
                            note.is_some(),
                            sideloaded
                        ],
                    )?;
                    if has_color && n > 0 {
                        tx.execute(
                            "UPDATE Bookmark SET Color = ?2 WHERE BookmarkID = ?1",
                            rusqlite::params![bookmark_id, color],
                        )?;
                    }
                    n
                }
                HighlightChange::Delete(bookmark_id) => tx.execute(
                    "DELETE FROM Bookmark WHERE BookmarkID = ?1 AND Type IN ('highlight', 'note')
                       AND VolumeID LIKE ?2",
                    rusqlite::params![bookmark_id, sideloaded],
                )?,
            };
            if n > 0 {
                changed.push(change.bookmark_id().to_owned());
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Removes sideloaded books from the Kobo: first their records in its
    /// database (see `details::remove`, one transaction, verified database
    /// versions only), then their files, the covers it saved for them, and
    /// folders left empty under the books folder. Only `.epub`, `.kepub.epub`
    /// and `.pdf` files at safe relative paths. Returns how many books' files
    /// were deleted.
    pub fn remove_books(&self, books: &[PathBuf]) -> Result<usize> {
        let mut checked = Vec::new();
        for rel in books {
            let rel = check_relative(rel)?;
            if !is_book_file(rel) {
                return Err(Error::BadKoboPath(rel.to_path_buf()));
            }
            checked.push(rel.to_path_buf());
        }
        let mut conn =
            rusqlite::Connection::open(self.mount.join(super::device::DB_RELATIVE_PATH))?;
        let version = super::details::db_version(&conn)?.unwrap_or(0);
        if !super::model::is_tested_db_version(version) {
            return Err(Error::UntestedKoboDb(version));
        }
        let ids: Vec<String> = checked.iter().map(|r| Self::volume_id(r)).collect();
        super::details::remove(&mut conn, &ids)?;
        drop(conn);
        let mut deleted = 0;
        for rel in &checked {
            self.forget_cover(rel)?;
            let path = self.mount.join(rel);
            if path.is_file() {
                std::fs::remove_file(&path)?;
                deleted += 1;
            }
            // Empty author folders go too, but never the top folder.
            let mut dir = rel.clone();
            while dir.pop() && dir.components().count() > 1 {
                if std::fs::remove_dir(self.mount.join(&dir)).is_err() {
                    break;
                }
            }
        }
        Ok(deleted)
    }

    /// Whether a file already exists at `relative` on the Kobo.
    pub fn exists(&self, relative: &Path) -> Result<bool> {
        Ok(self.mount.join(check_relative(relative)?).exists())
    }

    /// Copies `src` to `relative` on the Kobo, through a temporary name and a
    /// rename, so an unplugged cable never leaves half a book behind.
    pub fn copy_book(&self, src: &Path, relative: &Path) -> Result<PathBuf> {
        self.write_book(src, relative, false)
    }

    /// [`Self::copy_book`], replacing the book file already at `relative`
    /// (re-sending a book whose cover or details changed). Only a book file
    /// (`.epub`, `.kepub.epub`, `.pdf`) is ever replaced.
    pub fn replace_book(&self, src: &Path, relative: &Path) -> Result<PathBuf> {
        self.write_book(src, relative, true)
    }

    fn write_book(&self, src: &Path, relative: &Path, replace: bool) -> Result<PathBuf> {
        let relative = check_relative(relative)?;
        let dest = self.mount.join(relative);
        let is_book = is_book_file(relative);
        if dest.exists() && !(replace && is_book && dest.is_file()) {
            return Err(Error::AlreadyOnKobo(dest));
        }
        let dir = dest.parent().unwrap_or(&self.mount);
        std::fs::create_dir_all(dir)?;
        // Unique per write, so two sends (even from two programs) never share
        // a temporary file.
        static WRITES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let partial = dir.join(format!(
            ".{}.{}-{n}.word-hoard-partial",
            dest.file_name().unwrap_or_default().to_string_lossy(),
            std::process::id()
        ));
        let written = (|| -> std::io::Result<()> {
            let mut input = std::fs::File::open(src)?;
            let mut output = std::fs::File::create(&partial)?;
            std::io::copy(&mut input, &mut output)?;
            output.flush()?;
            output.sync_all()?;
            std::fs::rename(&partial, &dest)
        })();
        if let Err(err) = written {
            let _ = std::fs::remove_file(&partial);
            return Err(err.into());
        }
        Ok(dest)
    }
}

/// A relative path inside the Kobo's storage: no `..`, no root, no hidden
/// folders (`.kobo`, `.adds`, …), so a book can't land on the device's own
/// files.
fn check_relative(relative: &Path) -> Result<&Path> {
    let ok = relative.components().all(|c| match c {
        Component::Normal(part) => !part.to_string_lossy().starts_with('.'),
        _ => false,
    }) && relative.components().next().is_some();
    if ok {
        Ok(relative)
    } else {
        Err(Error::BadKoboPath(relative.to_path_buf()))
    }
}

/// A book file the writer may replace or remove: `.epub` (which covers
/// `.kepub.epub`) or `.pdf`.
fn is_book_file(relative: &Path) -> bool {
    let name = relative.to_string_lossy().to_ascii_lowercase();
    [".epub", ".pdf"].iter().any(|e| name.ends_with(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_kobo(root: &Path) {
        std::fs::create_dir_all(root.join(".kobo")).unwrap();
        std::fs::write(root.join(DB_RELATIVE_PATH), b"database").unwrap();
        std::fs::write(
            root.join(".kobo/version"),
            "N000000000123,4.9.77,4.45.23697,4.9.77,4.9.77,00000000-0000-0000-0000-000000000390",
        )
        .unwrap();
    }

    #[test]
    fn backs_up_then_copies_books_only_where_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let kobo = dir.path().join("KOBOeReader");
        fake_kobo(&kobo);
        let backups = dir.path().join("backups");
        let writer = DeviceWriter::open(&kobo, &backups).unwrap();
        assert!(writer.backup().starts_with(backups.join("N000000000123")));
        assert_eq!(
            std::fs::read(writer.backup().join("KoboReader.sqlite")).unwrap(),
            b"database"
        );

        let book = dir.path().join("book.kepub.epub");
        std::fs::write(&book, b"kepub").unwrap();
        let rel = Path::new("Books/Ursula K. Le Guin/The Dispossessed.kepub.epub");
        let dest = writer.copy_book(&book, rel).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"kepub");
        assert!(writer.exists(rel).unwrap());
        // No partial files left behind.
        let leftovers: Vec<_> = std::fs::read_dir(dest.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("partial"))
            .collect();
        assert!(leftovers.is_empty());

        // Never overwrites, never outside the storage, never on the Kobo's own files.
        assert!(matches!(
            writer.copy_book(&book, rel),
            Err(Error::AlreadyOnKobo(_))
        ));
        // Replacing a book file on purpose is allowed; nothing else is.
        std::fs::write(&book, b"kepub v2").unwrap();
        writer.replace_book(&book, rel).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"kepub v2");
        assert!(matches!(
            writer.replace_book(&book, Path::new(".kobo/KoboReader.sqlite")),
            Err(Error::BadKoboPath(_))
        ));
        std::fs::write(kobo.join("notes.txt"), b"mine").unwrap();
        assert!(matches!(
            writer.replace_book(&book, Path::new("notes.txt")),
            Err(Error::AlreadyOnKobo(_))
        ));
        for bad in [
            ".kobo/KoboReader.sqlite",
            "../outside.epub",
            "/abs.epub",
            "Books/.adds/x.epub",
            "",
        ] {
            assert!(
                matches!(
                    writer.copy_book(&book, Path::new(bad)),
                    Err(Error::BadKoboPath(_))
                ),
                "{bad}"
            );
        }
        assert_eq!(
            std::fs::read(kobo.join(DB_RELATIVE_PATH)).unwrap(),
            b"database"
        );
        assert_eq!(
            DeviceWriter::volume_id(rel),
            "file:///mnt/onboard/Books/Ursula K. Le Guin/The Dispossessed.kepub.epub"
        );
    }

    #[test]
    fn forgets_only_the_sent_books_saved_covers() {
        let dir = tempfile::tempdir().unwrap();
        let kobo = dir.path().join("KOBOeReader");
        fake_kobo(&kobo);
        let writer = DeviceWriter::open(&kobo, &dir.path().join("backups")).unwrap();
        let rel = Path::new("Books/Harry Harrison/The Hammer and the Cross.kepub.epub");
        let id = DeviceWriter::image_id(rel);
        assert_eq!(
            id,
            "file____mnt_onboard_Books_Harry_Harrison_The_Hammer_and_the_Cross_kepub_epub"
        );
        // Where the Kobo keeps them: worked out on a Libra Colour (146/160).
        let cache = kobo.join(".kobo-images/146/160");
        std::fs::create_dir_all(&cache).unwrap();
        for kind in ["N3_FULL", "N3_LIBRARY_FULL", "N3_LIBRARY_GRID"] {
            std::fs::write(cache.join(format!("{id} - {kind}.parsed")), b"old").unwrap();
        }
        let other = cache.join("file____mnt_onboard_Books_Other_kepub_epub - N3_FULL.parsed");
        std::fs::write(&other, b"keep").unwrap();
        std::fs::write(cache.join(format!("{id} - notes.txt")), b"keep").unwrap();
        assert_eq!(writer.forget_cover(rel).unwrap(), 3);
        assert!(other.is_file());
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 2);
        // Nothing saved: nothing to do.
        assert_eq!(
            writer
                .forget_cover(Path::new("Books/New.kepub.epub"))
                .unwrap(),
            0
        );
        assert!(matches!(
            writer.forget_cover(Path::new("../x.epub")),
            Err(Error::BadKoboPath(_))
        ));
    }

    #[test]
    fn refuses_folders_that_are_not_kobos() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            DeviceWriter::open(dir.path(), &dir.path().join("b")),
            Err(Error::NotAKobo(_))
        ));
    }
}
