use super::*;

impl BunneryApp {
    /// Show the folder picker, then copy the chosen folders' photos and videos
    /// into `Pictures\Imported` in the background.
    pub fn import_from_folders(&mut self, ctx: &Context) {
        if self.importing {
            return;
        }
        let folders = match import::pick_folders() {
            Ok(folders) => folders,
            Err(e) => {
                crate::logging::warn(format!("import: {e}"));
                self.show_import_notice(ctx, e);
                return;
            }
        };
        if folders.is_empty() {
            return;
        }
        self.start_import_paths(ctx, folders);
    }

    /// Import files or folders dropped onto the window into `Pictures\Imported`.
    pub fn import_dropped_paths(&mut self, ctx: &Context, paths: Vec<PathBuf>) {
        if self.importing {
            self.show_import_notice(
                ctx,
                "An import is already running. Wait for it to finish.".to_string(),
            );
            return;
        }
        if paths.is_empty() {
            return;
        }
        self.start_import_paths(ctx, paths);
    }

    fn start_import_paths(&mut self, ctx: &Context, paths: Vec<PathBuf>) {
        let (tx, rx) = channel();
        self.import_rx = Some(rx);
        self.importing = true;
        self.import_progress = (0, 0);
        self.import_notice = None;
        import::start_import(paths, tx);
        ctx.request_repaint();
    }

    pub(super) fn show_import_notice(&mut self, ctx: &Context, message: String) {
        crate::logging::info(message.clone());
        self.import_notice = Some(message);
        self.import_notice_until = ctx.input(|i| i.time) + 8.0;
    }

    pub(super) fn poll_import(&mut self, ctx: &Context) {
        let mut finished: Option<ImportSummary> = None;
        if let Some(rx) = &self.import_rx {
            loop {
                match rx.try_recv() {
                    Ok(ImportEvent::Progress { done, total }) => {
                        self.import_progress = (done, total);
                    }
                    Ok(ImportEvent::Finished(summary)) => {
                        finished = Some(summary);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.importing = false;
                        self.import_rx = None;
                        break;
                    }
                }
            }
        }
        if let Some(summary) = finished {
            self.importing = false;
            self.import_rx = None;
            let message = if summary.copied > 0 {
                let mut text = format!(
                    "Imported {} {}",
                    util::format_count(summary.copied),
                    if summary.copied == 1 { "item" } else { "items" }
                );
                if summary.failed > 0 {
                    text.push_str(&format!(", {} failed", summary.failed));
                }
                text.push_str(" into Pictures\\Imported");
                text
            } else if summary.failed > 0 {
                format!(
                    "Import failed for {} {}",
                    summary.failed,
                    if summary.failed == 1 { "item" } else { "items" }
                )
            } else if let Some(first) = summary.errors.first() {
                format!("Import: {first}")
            } else {
                "No photos or videos found to import.".to_string()
            };
            if summary.copied > 0 && !summary.errors.is_empty() {
                crate::logging::warn(format!("import: {}", summary.errors[0]));
            }
            self.show_import_notice(ctx, message);
            if summary.copied > 0 {
                // Index the new files so they appear in the gallery. Pass the
                // copied paths so the refresh reads them from disk directly and
                // does not depend on Windows Search having indexed them.
                self.start_refresh_with_imports(ctx, summary.copied_paths);
            }
        }
        if self.importing {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
        if self.import_notice.is_some() {
            if ctx.input(|i| i.time) < self.import_notice_until {
                ctx.request_repaint_after(Duration::from_millis(250));
            } else {
                self.import_notice = None;
            }
        }
    }
}
