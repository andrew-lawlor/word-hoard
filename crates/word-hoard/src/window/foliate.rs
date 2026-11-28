//! Foliate on this computer: its highlights and progress are imported when
//! Word Hoard starts and whenever Foliate saves (a watch on its data folder),
//! unless turned off in Preferences.

use super::*;

/// Setting: "1" turns off importing from Foliate.
pub(super) const FOLIATE_OFF: &str = "foliate_off";

/// Setting: "1" turns on keeping the reading position in step between the
/// Kobo and Foliate.
pub(super) const POSITION_SYNC_ON: &str = "position_sync_on";

/// Setting: "1" turns on keeping highlights in step between the Kobo and
/// Foliate.
pub(super) const HIGHLIGHT_SYNC_ON: &str = "highlight_sync_on";

/// A highlight sync to run on a worker thread (see
/// [`Window::highlight_sync_job`]).
pub(super) struct HighlightJob {
    mount: PathBuf,
    db: PathBuf,
}

impl HighlightJob {
    /// Syncs with every Foliate install found.
    pub(super) fn run(self) -> hoard_core::Result<hoard_core::store::highlights::HighlightSync> {
        let lib = hoard_core::Library::open(&self.db)?;
        let backups = hoard_core::local_dir().join("backups/kobo");
        let mut all = hoard_core::store::highlights::HighlightSync::default();
        for (dir, _) in foliate_dirs() {
            let s = lib.sync_highlights(&self.mount, &backups, &dir, false)?;
            all.to_kobo += s.to_kobo;
            all.to_foliate += s.to_foliate;
            all.edited += s.edited;
            all.deleted += s.deleted;
            all.books.extend(s.books);
            all.backup = all.backup.or(s.backup);
        }
        Ok(all)
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

/// Foliate's data folders here, with how it's installed.
pub(super) fn foliate_dirs() -> Vec<(PathBuf, &'static str)> {
    hoard_core::foliate::data_dirs(&home())
}

impl Window {
    /// Imports from Foliate now and watches for more (or stops watching,
    /// when turned off).
    pub(super) fn start_foliate(self: &Rc<Self>) {
        self.foliate_monitors.borrow_mut().clear();
        if self.flag(FOLIATE_OFF) {
            return;
        }
        for (dir, kind) in foliate_dirs() {
            self.import_foliate(dir.clone(), kind);
            let Ok(monitor) = gio::File::for_path(&dir)
                .monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
            else {
                continue;
            };
            let weak = Rc::downgrade(self);
            monitor.connect_changed(move |_, file, _, event| {
                let Some(this) = weak.upgrade() else { return };
                let is_book = file
                    .path()
                    .is_some_and(|p| p.extension().is_some_and(|e| e == "json"));
                let saved = matches!(
                    event,
                    gio::FileMonitorEvent::ChangesDoneHint
                        | gio::FileMonitorEvent::Created
                        | gio::FileMonitorEvent::Deleted
                        | gio::FileMonitorEvent::MovedIn
                        | gio::FileMonitorEvent::Renamed
                );
                if is_book && saved {
                    this.import_foliate_soon(dir.clone(), kind);
                }
            });
            self.foliate_monitors.borrow_mut().push(monitor);
        }
    }

    /// Foliate saves often while you read: import once things settle.
    fn import_foliate_soon(self: &Rc<Self>, dir: PathBuf, kind: &'static str) {
        if let Some(pending) = self.foliate_pending.borrow_mut().take() {
            pending.remove();
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            if let Some(this) = weak.upgrade() {
                this.foliate_pending.borrow_mut().take();
                this.import_foliate(dir, kind);
            }
        });
        *self.foliate_pending.borrow_mut() = Some(id);
    }

    fn import_foliate(self: &Rc<Self>, dir: PathBuf, kind: &'static str) {
        let Some(db) = self.lib.borrow().path().map(std::path::Path::to_path_buf) else {
            return;
        };
        // Highlights first, so the import sees both readers in step.
        let job = self.highlight_sync_job();
        let had_job = job.is_some();
        let this = self.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                let highlights = job.map(HighlightJob::run);
                let import = hoard_core::Library::open(&db)
                    .and_then(|mut lib| lib.import_foliate(&dir, kind));
                (highlights, import)
            })
            .await;
            let (highlights, result) = match result {
                Ok((h, r)) => (h, Ok(r)),
                Err(e) => (None, Err(e)),
            };
            if had_job {
                this.highlights_syncing.set(false);
            }
            this.highlights_synced(highlights);
            match result {
                Ok(Ok(stats)) if !stats.is_empty() => {
                    this.rebuild_sidebar();
                    if this.current.get() == Nav::Library {
                        this.refresh_library_books();
                    } else {
                        this.reload();
                    }
                    if stats.annotations_new > 0 {
                        this.toast(&format!(
                            "{} from Foliate",
                            plural(stats.annotations_new, "new highlight", "new highlights")
                        ));
                    }
                }
                Ok(Ok(_)) => {}
                Ok(Err(err)) => eprintln!("word-hoard: couldn’t import from Foliate: {err}"),
                Err(_) => {}
            }
            // Foliate moved on: the Kobo follows, if it's connected.
            this.sync_positions();
        });
    }

    /// The highlight sync to run now, if it's on, Foliate is on, the Kobo is
    /// connected, and nothing is being sent or synced already. The caller
    /// runs it on a worker thread, then clears `highlights_syncing`.
    pub(super) fn highlight_sync_job(&self) -> Option<HighlightJob> {
        if !self.flag(HIGHLIGHT_SYNC_ON)
            || self.flag(FOLIATE_OFF)
            || self.sending.get()
            || self.importing.get()
            || self.highlights_syncing.get()
        {
            return None;
        }
        let mount = self.kobo.borrow().as_ref()?.root.clone();
        let db = self.lib.borrow().path()?.to_path_buf();
        self.highlights_syncing.set(true);
        Some(HighlightJob { mount, db })
    }

    /// Says what a highlight sync did; whether it changed anything.
    pub(super) fn highlights_synced(
        self: &Rc<Self>,
        result: Option<hoard_core::Result<hoard_core::store::highlights::HighlightSync>>,
    ) -> bool {
        match result {
            Some(Ok(s)) if !s.is_empty() => {
                // Worth seeing, like a position sync: it stays up longer.
                let toast = adw::Toast::new(&highlight_message(&s, self.kobo_name()));
                toast.set_timeout(15);
                self.add_toast(toast);
                self.reload();
                true
            }
            Some(Err(hoard_core::Error::UntestedKoboDb(_))) | Some(Ok(_)) | None => false,
            Some(Err(err)) => {
                self.error("Couldn’t Sync Highlights", err);
                false
            }
        }
    }

    /// Brings the reading position into step between the connected Kobo and
    /// Foliate, in the background, if turned on in Preferences. The Kobo's
    /// database is backed up first, and only when a position goes to it.
    pub(super) fn sync_positions(self: &Rc<Self>) {
        if !self.flag(POSITION_SYNC_ON)
            || self.flag(FOLIATE_OFF)
            || self.sending.get()
            || self.importing.get()
            || self.highlights_syncing.get()
        {
            return self.report_nothing_new();
        }
        let Some(mount) = self.kobo.borrow().as_ref().map(|k| k.root.clone()) else {
            return self.report_nothing_new();
        };
        let Some(db) = self.lib.borrow().path().map(std::path::Path::to_path_buf) else {
            return self.report_nothing_new();
        };
        let backups = hoard_core::local_dir().join("backups/kobo");
        let this = self.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                let lib = hoard_core::Library::open(&db)?;
                let mut moves = Vec::new();
                for (dir, _) in foliate_dirs() {
                    moves.extend(lib.sync_positions(&mount, &backups, &dir, false)?.moves);
                }
                Ok::<_, hoard_core::Error>(moves)
            })
            .await;
            match result {
                Ok(Ok(moves)) if !moves.is_empty() => {
                    // The position is the news from this connection.
                    this.nothing_new_pending.set(false);
                    use hoard_core::store::positions::Reader;
                    let message = match moves.as_slice() {
                        [m] => {
                            let pct = (m.fraction * 100.0).round();
                            match m.to {
                                Reader::Kobo => format!(
                                    "{} now opens on your {} where you left off in Foliate ({pct}%)",
                                    m.title,
                                    this.kobo_name()
                                ),
                                Reader::Foliate => format!(
                                    "{} now opens in Foliate where you left off on your {} ({pct}%)",
                                    m.title,
                                    this.kobo_name()
                                ),
                            }
                        }
                        _ => format!(
                            "{} now open where you left off on your other reader",
                            plural(moves.len(), "book", "books")
                        ),
                    };
                    // A change made on a device, worth seeing: it stays up
                    // longer, and later messages queue behind it instead
                    // of replacing it.
                    let toast = adw::Toast::new(&message);
                    toast.set_timeout(15);
                    this.add_toast(toast);
                    this.reload();
                }
                Ok(Ok(_)) => {}
                Ok(Err(hoard_core::Error::UntestedKoboDb(_))) => {}
                Ok(Err(err)) => this.error("Couldn’t Sync the Reading Position", err),
                Err(_) => {}
            }
            this.report_nothing_new();
        });
    }
}

/// What a highlight sync did, for its message.
fn highlight_message(s: &hoard_core::store::highlights::HighlightSync, kobo: &str) -> String {
    let n = |count: usize| plural(count, "highlight", "highlights");
    let mut parts = Vec::new();
    if s.to_kobo > 0 {
        parts.push(format!("{} copied to your {kobo}", n(s.to_kobo)));
    }
    if s.to_foliate > 0 {
        parts.push(format!("{} copied to Foliate", n(s.to_foliate)));
    }
    if s.edited > 0 {
        parts.push(format!("{} updated", n(s.edited)));
    }
    if s.deleted > 0 {
        parts.push(format!("{} deleted", n(s.deleted)));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_a_highlight_sync_did() {
        let s = hoard_core::store::highlights::HighlightSync {
            to_kobo: 2,
            to_foliate: 1,
            deleted: 1,
            ..Default::default()
        };
        assert_eq!(
            highlight_message(&s, "Kobo"),
            "2 highlights copied to your Kobo · 1 highlight copied to Foliate · 1 highlight deleted"
        );
    }
}
