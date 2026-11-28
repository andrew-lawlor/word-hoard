//! Keeping highlights in step between the Kobo and Foliate.
//!
//! For each book both have with the same text (see
//! [`Library::shared_books`]), the readers themselves are what counts:
//!
//! - a highlight in only one is copied to the other, and the two are linked
//!   (`highlight_link`), so the library treats them as one annotation;
//! - when a linked highlight's note or colour changes in one, the other
//!   follows (if both changed, the later change wins);
//! - when one of a linked pair is deleted, so is the other, but only once
//!   the copy has been seen in its reader after it was written. A copy that
//!   vanished before then (Foliate, open on the book, saved over it) is
//!   written again instead.
//!
//! Only highlights and notes, never markups or bookmarks. The Kobo's
//! database is backed up before it's written.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::params;

use super::Library;
use super::positions::{SharedBook, copy_kobo_db};
use crate::Result;
use crate::foliate::AnnotationChange;
use crate::kobo::writer::{DeviceWriter, HighlightChange, KoboHighlight};
use crate::position::Spot;

/// What a highlight sync did (or, in a dry run, would do).
#[derive(Debug, Default)]
pub struct HighlightSync {
    /// Highlights copied to the Kobo, and to Foliate.
    pub to_kobo: usize,
    pub to_foliate: usize,
    /// Notes or colours brought into step.
    pub edited: usize,
    /// Highlights deleted because their copy was deleted in the other reader.
    pub deleted: usize,
    /// The titles of the books changed.
    pub books: Vec<String>,
    /// The Kobo database backup, if the Kobo was written.
    pub backup: Option<PathBuf>,
}

impl HighlightSync {
    pub fn is_empty(&self) -> bool {
        self.to_kobo + self.to_foliate + self.edited + self.deleted == 0
    }
}

/// A highlight as one reader has it.
#[derive(Debug, Clone)]
struct Mark {
    id: String,
    /// Where it is (`None` if it can't be placed in this copy's text).
    range: Option<(Spot, Spot)>,
    text: String,
    note: Option<String>,
    /// Word Hoard's colour name.
    color: String,
    created: Option<DateTime<Utc>>,
    modified: Option<DateTime<Utc>>,
}

#[derive(Debug)]
struct Link {
    kobo_id: String,
    foliate_id: String,
    note: Option<String>,
    color: String,
    confirmed: bool,
}

/// A colour as the Kobo can show it: its four, anything else yellow. Links
/// keep colours this way, so a colour only Foliate has isn't taken for a
/// change on the Kobo.
fn kobo_shade(name: &str) -> &'static str {
    crate::color::kobo_color(kobo_index(name))
}

fn kobo_index(name: &str) -> i64 {
    match name {
        "pink" => 1,
        "blue" => 2,
        "green" => 3,
        _ => 0,
    }
}

fn clean_note(note: Option<String>) -> Option<String> {
    note.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty())
}

/// A UUID-shaped ID for a highlight Word Hoard adds to the Kobo, from what
/// makes it unique.
fn new_bookmark_id(seed: &str) -> String {
    let h = blake3::hash(format!("{seed}\n{}", Utc::now().to_rfc3339()).as_bytes()).to_hex();
    let h = h.as_str();
    format!(
        "{}-{}-4{}-a{}-{}",
        &h[..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..32]
    )
}

/// The Kobo's highlights in the book `content_id`, placed in its copy.
fn kobo_marks(conn: &rusqlite::Connection, book: &SharedBook) -> Result<Vec<Mark>> {
    let has_color = conn
        .prepare("SELECT 1 FROM pragma_table_info('Bookmark') WHERE name = 'Color'")?
        .exists([])?;
    let mut stmt = conn.prepare(&format!(
        "SELECT BookmarkID, ContentID, StartContainerPath, StartOffset, EndContainerPath,
                EndOffset, Text, Annotation, {}, DateCreated, DateModified
         FROM Bookmark WHERE VolumeID = ?1 AND Type IN ('highlight', 'note')
           AND coalesce(Hidden, 'false') NOT IN ('true', 1)",
        if has_color { "Color" } else { "0" }
    ))?;
    let rows = stmt.query_map([&book.content_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, Option<i64>>(8)?,
            r.get::<_, Option<String>>(9)?,
            r.get::<_, Option<String>>(10)?,
        ))
    })?;
    let file = book
        .content_id
        .strip_prefix("file://")
        .unwrap_or(&book.content_id);
    let mut marks = Vec::new();
    for row in rows {
        let (
            id,
            chapter_id,
            start_path,
            start,
            end_path,
            end,
            text,
            note,
            color,
            created,
            modified,
        ) = row?;
        // `<book>!<folder>!<file>` → the chapter's zip path.
        let chapter = chapter_id
            .strip_prefix(&book.content_id)
            .or_else(|| chapter_id.strip_prefix(file))
            .and_then(|r| r.strip_prefix('!'))
            .map(|r| r.replace('!', "/").trim_start_matches('/').to_owned());
        let span = |p: &str| p.trim_start_matches("span#").replace('\\', "");
        let range = chapter.and_then(|chapter| {
            let a = book.kepub.from_kobo_point(
                &chapter,
                &span(&start_path),
                usize::try_from(start).ok()?,
            )?;
            let b = book.kepub.from_kobo_point(
                &chapter,
                &span(&end_path),
                usize::try_from(end).ok()?,
            )?;
            Some((a.min(b), a.max(b)))
        });
        marks.push(Mark {
            id,
            range,
            text: text.map(|t| t.trim().to_owned()).unwrap_or_default(),
            note: clean_note(note),
            color: crate::color::kobo_color(color.unwrap_or(0)).to_owned(),
            created: created.as_deref().and_then(super::positions::kobo_time),
            modified: modified.as_deref().and_then(super::positions::kobo_time),
        });
    }
    Ok(marks)
}

/// Foliate's highlights in the book, placed in the library's EPUB.
fn foliate_marks(book: &SharedBook) -> Vec<Mark> {
    book.foliate
        .annotations
        .iter()
        .map(|a| Mark {
            id: a.bookmark_id.clone(),
            range: book.epub.range_from_cfi(&a.start.container_path),
            text: a.text.clone().unwrap_or_default(),
            note: a.note.clone(),
            color: a.color.clone(),
            created: a.created,
            modified: a.modified,
        })
        .collect()
}

fn overlap(a: (Spot, Spot), b: (Spot, Spot)) -> bool {
    a.0.spine == b.0.spine && a.0 < b.1 && b.0 < a.1
}

/// Changes for one book, and the links as they'll be once they're made.
#[derive(Default)]
struct Plan {
    kobo: Vec<HighlightChange>,
    foliate: Vec<AnnotationChange>,
    /// (kobo_id, foliate_id, cfi, note, colour, confirmed)
    links: Vec<(String, String, String, Option<String>, String, bool)>,
    unlink: Vec<String>,
}

impl Library {
    fn links(&self, book_id: i64) -> Result<Vec<Link>> {
        let mut stmt = self.conn.prepare(
            "SELECT kobo_id, foliate_id, note, color, confirmed FROM highlight_link WHERE book_id = ?1",
        )?;
        let links = stmt
            .query_map([book_id], |r| {
                Ok(Link {
                    kobo_id: r.get(0)?,
                    foliate_id: r.get(1)?,
                    note: r.get(2)?,
                    color: r.get(3)?,
                    confirmed: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(links)
    }

    /// Brings highlights on the Kobo mounted at `mount` and in Foliate's data
    /// folder `foliate_dir` into step (see the module notes). The Kobo's
    /// database is backed up into `backups` first, and only if it changes.
    /// With `dry_run`, nothing is written and nothing recorded.
    pub fn sync_highlights(
        &self,
        mount: &Path,
        backups: &Path,
        foliate_dir: &Path,
        dry_run: bool,
    ) -> Result<HighlightSync> {
        let mut out = HighlightSync::default();
        let (_work, copy) = copy_kobo_db(mount)?;
        let (shared, _) = self.shared_books(mount, &copy, foliate_dir)?;
        let conn = rusqlite::Connection::open(&copy)?;
        let mut plans = Vec::new();
        for book in &shared {
            let plan = self.plan_highlights(&conn, book, &mut out)?;
            if !plan.kobo.is_empty() || !plan.foliate.is_empty() {
                out.books.push(book.title.clone());
            }
            plans.push((book, plan));
        }
        if dry_run {
            return Ok(out);
        }
        // The Kobo first, all at once; then each Foliate file.
        let kobo_changes: Vec<HighlightChange> =
            plans.iter().flat_map(|(_, p)| p.kobo.clone()).collect();
        let written: HashSet<String> = if kobo_changes.is_empty() {
            HashSet::new()
        } else {
            let writer = DeviceWriter::open(mount, backups)?;
            let done = writer.change_highlights(&kobo_changes)?;
            out.backup = Some(writer.backup().to_path_buf());
            done.into_iter().collect()
        };
        let now = Utc::now().to_rfc3339();
        for (book, plan) in &plans {
            crate::foliate::change_annotations(&book.foliate.path, &plan.foliate)?;
            for kobo_id in &plan.unlink {
                self.conn
                    .execute("DELETE FROM highlight_link WHERE kobo_id = ?1", [kobo_id])?;
            }
            for (kobo_id, foliate_id, cfi, note, color, confirmed) in &plan.links {
                // A Kobo copy that wasn't written (its chapter unknown to
                // the Kobo yet) isn't linked; the next sync tries again.
                let added_to_kobo = plan
                    .kobo
                    .iter()
                    .any(|c| matches!(c, HighlightChange::Add(h) if &h.bookmark_id == kobo_id));
                if added_to_kobo && !written.contains(kobo_id) {
                    continue;
                }
                self.conn.execute(
                    // A newer link for either highlight replaces the old.
                    "INSERT OR REPLACE INTO highlight_link
                        (kobo_id, foliate_id, book_id, foliate_cfi, note, color, confirmed, synced_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![kobo_id, foliate_id, book.book_id, cfi, note, color, confirmed, now],
                )?;
            }
        }
        Ok(out)
    }

    fn plan_highlights(
        &self,
        conn: &rusqlite::Connection,
        book: &SharedBook,
        out: &mut HighlightSync,
    ) -> Result<Plan> {
        let kobo: HashMap<String, Mark> = kobo_marks(conn, book)?
            .into_iter()
            .map(|m| (m.id.clone(), m))
            .collect();
        let foliate: HashMap<String, Mark> = foliate_marks(book)
            .into_iter()
            .map(|m| (m.id.clone(), m))
            .collect();
        let cfi_of: HashMap<&str, &str> = book
            .foliate
            .annotations
            .iter()
            .map(|a| (a.bookmark_id.as_str(), a.start.container_path.as_str()))
            .collect();
        let mut plan = Plan::default();
        let mut used_k: HashSet<String> = HashSet::new();
        let mut used_f: HashSet<String> = HashSet::new();
        let now = Utc::now();

        for link in self.links(book.book_id)? {
            let (k, f) = (kobo.get(&link.kobo_id), foliate.get(&link.foliate_id));
            match (k, f) {
                (Some(k), Some(f)) => {
                    used_k.insert(k.id.clone());
                    used_f.insert(f.id.clone());
                    let k_changed =
                        k.note != link.note || kobo_shade(&k.color) != link.color.as_str();
                    let f_changed =
                        f.note != link.note || kobo_shade(&f.color) != link.color.as_str();
                    let winner = match (k_changed, f_changed) {
                        (false, false) => None,
                        (true, false) => Some(true),
                        (false, true) => Some(false),
                        (true, true) => Some(k.modified >= f.modified),
                    };
                    let cfi = cfi_of[f.id.as_str()].to_owned();
                    let (note, color) = match winner {
                        Some(true) => {
                            plan.foliate.push(AnnotationChange::Edit {
                                cfi: cfi.clone(),
                                note: k.note.clone(),
                                color: k.color.clone(),
                                modified: now,
                            });
                            out.edited += 1;
                            (k.note.clone(), k.color.clone())
                        }
                        Some(false) => {
                            plan.kobo.push(HighlightChange::Edit {
                                bookmark_id: k.id.clone(),
                                note: f.note.clone(),
                                color: kobo_index(&f.color),
                                modified: now,
                            });
                            out.edited += 1;
                            (f.note.clone(), f.color.clone())
                        }
                        None => (link.note.clone(), link.color.clone()),
                    };
                    if winner.is_some() || !link.confirmed {
                        plan.links.push((
                            k.id.clone(),
                            f.id.clone(),
                            cfi,
                            note,
                            kobo_shade(&color).to_owned(),
                            true,
                        ));
                    }
                }
                // Deleted in Foliate: delete it on the Kobo too, unless the
                // copy was never seen there (then it's written again).
                (Some(k), None) => {
                    plan.unlink.push(link.kobo_id.clone());
                    if link.confirmed {
                        used_k.insert(k.id.clone());
                        plan.kobo.push(HighlightChange::Delete(k.id.clone()));
                        out.deleted += 1;
                    }
                }
                (None, Some(f)) => {
                    plan.unlink.push(link.kobo_id.clone());
                    if link.confirmed {
                        used_f.insert(f.id.clone());
                        plan.foliate.push(AnnotationChange::Delete {
                            cfi: cfi_of[f.id.as_str()].to_owned(),
                        });
                        out.deleted += 1;
                    }
                }
                (None, None) => plan.unlink.push(link.kobo_id.clone()),
            }
        }

        // Highlights both readers already have (made in each, or synced
        // before Word Hoard kept links): link them.
        let mut lone_k: Vec<&Mark> = kobo
            .values()
            .filter(|m| !used_k.contains(&m.id) && m.range.is_some())
            .collect();
        lone_k.sort_by_key(|m| m.range);
        let mut lone_f: Vec<&Mark> = foliate
            .values()
            .filter(|m| !used_f.contains(&m.id) && m.range.is_some())
            .collect();
        lone_f.sort_by_key(|m| m.range);
        let comparable = |t: &str| crate::normalize::comparable_text(t);
        lone_k.retain(|k| {
            let Some(i) = lone_f.iter().position(|f| {
                overlap(k.range.unwrap(), f.range.unwrap())
                    && comparable(&k.text) == comparable(&f.text)
            }) else {
                return true;
            };
            let f = lone_f.remove(i);
            plan.links.push((
                k.id.clone(),
                f.id.clone(),
                cfi_of[f.id.as_str()].to_owned(),
                k.note.clone(),
                kobo_shade(&k.color).to_owned(),
                true,
            ));
            false
        });

        // Only on the Kobo: copy to Foliate.
        for k in lone_k {
            let (start, end) = k.range.unwrap();
            let Some(cfi) = book.epub.range_to_cfi(start, end) else {
                continue;
            };
            let text = if k.text.is_empty() {
                book.epub.text_between(start, end)
            } else {
                k.text.clone()
            };
            plan.foliate.push(AnnotationChange::Add {
                cfi: cfi.clone(),
                text,
                note: k.note.clone(),
                color: k.color.clone(),
                created: k.created.unwrap_or(now),
                modified: k.modified.or(k.created).unwrap_or(now),
            });
            plan.links.push((
                k.id.clone(),
                crate::foliate::annotation_id(&book.foliate.identifier, &cfi),
                cfi,
                k.note.clone(),
                kobo_shade(&k.color).to_owned(),
                false,
            ));
            out.to_foliate += 1;
        }

        // Only in Foliate: copy to the Kobo.
        for f in lone_f {
            let (start, end) = f.range.unwrap();
            let (Some((start_span, start_offset)), Some((end_span, end_offset)), Some(chapter)) = (
                book.kepub.to_kobo_point(start, false),
                book.kepub.to_kobo_point(end, true),
                book.kepub.chapter_path(start.spine),
            ) else {
                continue;
            };
            let bookmark_id = new_bookmark_id(&f.id);
            let text = if f.text.is_empty() {
                book.kepub.text_between(start, end)
            } else {
                f.text.clone()
            };
            plan.kobo.push(HighlightChange::Add(KoboHighlight {
                bookmark_id: bookmark_id.clone(),
                volume_id: book.content_id.clone(),
                chapter: chapter.to_owned(),
                start_span,
                start_offset,
                end_span,
                end_offset,
                text,
                note: f.note.clone(),
                color: kobo_index(&f.color),
                chapter_progress: book.kepub.chapter_fraction(start),
                created: f.created.unwrap_or(now),
                modified: f.modified.or(f.created).unwrap_or(now),
            }));
            plan.links.push((
                bookmark_id,
                f.id.clone(),
                cfi_of[f.id.as_str()].to_owned(),
                f.note.clone(),
                kobo_shade(&f.color).to_owned(),
                false,
            ));
            out.to_kobo += 1;
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kobo::model::{AnnotationKind, KoboBook, KoboBookmark, KoboSnapshot, Position};
    use crate::store::positions::tests::{World, world};

    fn db(w: &World) -> rusqlite::Connection {
        rusqlite::Connection::open(w.kobo.join(".kobo/KoboReader.sqlite")).unwrap()
    }

    /// The Kobo has processed the book: its chapters are in the database.
    fn chapters(w: &World) {
        let file = w.content_id.strip_prefix("file://").unwrap();
        for ch in ["ch1.xhtml", "ch2.xhtml"] {
            db(w).execute(
                "INSERT INTO content (ContentID, ContentType, Title, BookID) VALUES (?1, 9, ?2, ?3)",
                params![format!("{file}!OEBPS!{ch}"), ch, w.content_id],
            )
            .unwrap();
        }
    }

    /// "first chapter", highlighted on the Kobo in chapter one.
    fn kobo_highlight(w: &World, id: &str, note: &str) {
        let file = w.content_id.strip_prefix("file://").unwrap();
        db(w)
            .execute(
                "INSERT INTO Bookmark (BookmarkID, VolumeID, ContentID, StartContainerPath,
                StartContainerChildIndex, StartOffset, EndContainerPath, EndContainerChildIndex,
                EndOffset, Text, Annotation, DateCreated, DateModified, Hidden, Type, Color)
             VALUES (?1, ?2, ?3, 'span#kobo\\.2\\.1', -99, 4, 'span#kobo\\.2\\.1', -99, 17,
                'first chapter', ?4, '2030-01-01T10:00:00.000', '2030-01-01T10:00:00Z', 'false',
                ?5, 3)",
                params![
                    id,
                    w.content_id,
                    format!("{file}!OEBPS!ch1.xhtml"),
                    note,
                    if note.is_empty() { "highlight" } else { "note" }
                ],
            )
            .unwrap();
    }

    fn kobo_rows(w: &World) -> Vec<(String, String, String, String, i64)> {
        db(w)
            .prepare(
                "SELECT BookmarkID, StartContainerPath, Text, Annotation, Color FROM Bookmark
             WHERE VolumeID = ?1 ORDER BY DateCreated",
            )
            .unwrap()
            .query_map([&w.content_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn foliate_json(w: &World) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(w.foliate.join("t.json")).unwrap()).unwrap()
    }

    fn set_foliate_annotations(w: &World, annotations: serde_json::Value) {
        let mut json = foliate_json(w);
        json["annotations"] = annotations;
        std::fs::write(w.foliate.join("t.json"), json.to_string()).unwrap();
    }

    fn sync(w: &World) -> HighlightSync {
        w.lib
            .sync_highlights(&w.kobo, &w.backups, &w.foliate, false)
            .unwrap()
    }

    #[test]
    fn copies_each_readers_highlights_to_the_other_and_keeps_them_in_step() {
        let w = world();
        chapters(&w);
        w.foliate_at("epubcfi(/6/2!/4/4/1:0)");
        kobo_highlight(&w, "k1", "");
        // In Foliate: "Near the end" in chapter two, magenta, with a note.
        set_foliate_annotations(
            &w,
            serde_json::json!([{
                "value": "epubcfi(/6/4!/4/6,/1:0,/1:12)", "color": "magenta",
                "text": "Near the end", "note": "ending",
                "created": "2030-01-02T10:00:00.000Z", "modified": "2030-01-02T10:00:00.000Z"
            }]),
        );

        let dry = w
            .lib
            .sync_highlights(&w.kobo, &w.backups, &w.foliate, true)
            .unwrap();
        assert_eq!((dry.to_kobo, dry.to_foliate), (1, 1));
        assert_eq!(kobo_rows(&w).len(), 1, "a dry run writes nothing");

        let s = sync(&w);
        assert_eq!((s.to_kobo, s.to_foliate), (1, 1), "{s:?}");
        assert!(s.backup.is_some(), "backed up first");

        // Foliate has the Kobo's highlight, at the same words, in green.
        let json = foliate_json(&w);
        let copy = &json["annotations"][1];
        assert_eq!(copy["text"], "first chapter");
        assert_eq!(copy["color"], "lime");
        let (start, end) = w
            .lib
            .shared_books(&w.kobo, &w.kobo.join(".kobo/KoboReader.sqlite"), &w.foliate)
            .unwrap()
            .0[0]
            .epub
            .range_from_cfi(copy["value"].as_str().unwrap())
            .unwrap();
        assert_eq!((start.spine, start.offset, end.offset), (0, 7, 20));

        // The Kobo has Foliate's, in its chapter-two span, pink, a note.
        let rows = kobo_rows(&w);
        assert_eq!(rows.len(), 2);
        let (_, span, text, note, color) = &rows[1];
        assert!(span.starts_with("span#kobo\\.3\\."), "{span}");
        assert_eq!(
            (text.as_str(), note.as_str(), *color),
            ("Near the end", "ending", 1)
        );

        // In step: nothing to do.
        assert!(sync(&w).is_empty());

        // The note changes on the Kobo: Foliate follows.
        db(&w)
            .execute(
                "UPDATE Bookmark SET Annotation = 'new note', Type = 'note' WHERE BookmarkID = 'k1'",
                [],
            )
            .unwrap();
        assert_eq!(sync(&w).edited, 1);
        assert_eq!(foliate_json(&w)["annotations"][1]["note"], "new note");
        assert!(sync(&w).is_empty());

        // Deleted in Foliate: deleted on the Kobo.
        let mut json = foliate_json(&w);
        json["annotations"].as_array_mut().unwrap().remove(0);
        set_foliate_annotations(&w, json["annotations"].clone());
        let s = sync(&w);
        assert_eq!(s.deleted, 1);
        let rows = kobo_rows(&w);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "k1");

        // Deleted on the Kobo: deleted in Foliate.
        db(&w)
            .execute("DELETE FROM Bookmark WHERE BookmarkID = 'k1'", [])
            .unwrap();
        assert_eq!(sync(&w).deleted, 1);
        assert_eq!(foliate_json(&w)["annotations"], serde_json::json!([]));
        assert!(sync(&w).is_empty());
    }

    #[test]
    fn a_copy_lost_before_it_was_seen_is_written_again() {
        let w = world();
        chapters(&w);
        w.foliate_at("epubcfi(/6/2!/4/4/1:0)");
        kobo_highlight(&w, "k1", "");
        assert_eq!(sync(&w).to_foliate, 1);
        // Foliate, open on the book, saves its own copy over the sync.
        w.foliate_at("epubcfi(/6/2!/4/4/1:0)");
        let s = sync(&w);
        assert_eq!((s.deleted, s.to_foliate), (0, 1), "{s:?}");
        assert_eq!(kobo_rows(&w).len(), 1, "the Kobo keeps its highlight");
        assert_eq!(foliate_json(&w)["annotations"][0]["text"], "first chapter");
    }

    #[test]
    fn the_library_sees_a_highlight_and_its_copy_as_one() {
        let mut w = world();
        chapters(&w);
        w.foliate_at("epubcfi(/6/2!/4/4/1:0)");
        kobo_highlight(&w, "k1", "");
        sync(&w);

        let device = crate::kobo::DeviceInfo::identify(&w.kobo).unwrap();
        let file = w.content_id.strip_prefix("file://").unwrap().to_owned();
        let snapshot = KoboSnapshot {
            db_version: 176,
            books: vec![KoboBook {
                volume_id: w.content_id.clone(),
                title: "T".into(),
                author: None,
                publisher: None,
                isbn: None,
                language: None,
                series: None,
                series_number: None,
                image_id: None,
                percent_read: None,
                last_read: None,
            }],
            bookmarks: vec![KoboBookmark {
                bookmark_id: "k1".into(),
                volume_id: w.content_id.clone(),
                content_id: format!("{file}!OEBPS!ch1.xhtml"),
                kind: AnnotationKind::Highlight,
                text: Some("first chapter".into()),
                note: None,
                color: "green".into(),
                start: Position {
                    container_path: "span#kobo\\.2\\.1".into(),
                    child_index: -99,
                    offset: 4,
                },
                end: Position {
                    container_path: "span#kobo\\.2\\.1".into(),
                    child_index: -99,
                    offset: 17,
                },
                chapter_progress: 0.1,
                chapter_title: Some("One".into()),
                spine_index: Some(0),
                created: None,
                modified: None,
                extra_data: None,
            }],
            ..Default::default()
        };
        assert_eq!(
            w.lib
                .import(&snapshot, &device, false)
                .unwrap()
                .annotations_new,
            1
        );
        let dir = w.foliate.clone();
        let s = w.lib.import_foliate(&dir, "flatpak").unwrap();
        assert_eq!(s.annotations_new, 0, "Foliate's copy is the same highlight");
        let n: i64 = w
            .lib
            .conn
            .query_row("SELECT count(*) FROM annotation", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        // It keeps the Kobo's place and colour.
        let (content, color, title): (String, String, Option<String>) = w
            .lib
            .conn
            .query_row(
                "SELECT content_id, color, chapter_title FROM annotation",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert!(content.ends_with("ch1.xhtml"), "{content}");
        assert_eq!(color, "green");
        assert_eq!(title.as_deref(), Some("One"));
    }

    #[test]
    fn a_foliate_colour_the_kobo_cant_show_stays_in_the_library() {
        let mut w = world();
        chapters(&w);
        w.foliate_at("epubcfi(/6/2!/4/4/1:0)");
        set_foliate_annotations(
            &w,
            serde_json::json!([{
                "value": "epubcfi(/6/4!/4/6,/1:0,/1:12)", "color": "aqua",
                "text": "Near the end", "note": ""
            }]),
        );
        let dir = w.foliate.clone();
        w.lib.import_foliate(&dir, "flatpak").unwrap();
        assert_eq!(sync(&w).to_kobo, 1);
        let (id, start, end): (String, String, i64) = db(&w)
            .query_row(
                "SELECT BookmarkID, StartContainerPath, EndOffset FROM Bookmark WHERE Text = 'Near the end'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        let file = w.content_id.strip_prefix("file://").unwrap().to_owned();
        let bookmark = KoboBookmark {
            bookmark_id: id,
            volume_id: w.content_id.clone(),
            content_id: format!("{file}!OEBPS!ch2.xhtml"),
            kind: AnnotationKind::Highlight,
            text: Some("Near the end".into()),
            note: None,
            color: "yellow".into(),
            start: Position {
                container_path: start.clone(),
                child_index: -99,
                offset: 0,
            },
            end: Position {
                container_path: start,
                child_index: -99,
                offset: end,
            },
            chapter_progress: 0.9,
            chapter_title: Some("Two".into()),
            spine_index: Some(1),
            created: None,
            modified: None,
            extra_data: None,
        };
        let snapshot = KoboSnapshot {
            db_version: 176,
            books: vec![KoboBook {
                volume_id: w.content_id.clone(),
                title: "T".into(),
                author: None,
                publisher: None,
                isbn: None,
                language: None,
                series: None,
                series_number: None,
                image_id: None,
                percent_read: None,
                last_read: None,
            }],
            bookmarks: vec![bookmark],
            ..Default::default()
        };
        let device = crate::kobo::DeviceInfo::identify(&w.kobo).unwrap();
        let s = w.lib.import(&snapshot, &device, false).unwrap();
        assert_eq!((s.annotations_new, s.annotations_updated), (0, 0), "{s:?}");
        let color: String = w
            .lib
            .conn
            .query_row("SELECT color FROM annotation", [], |r| r.get(0))
            .unwrap();
        assert_eq!(color, "cyan");
    }
}
