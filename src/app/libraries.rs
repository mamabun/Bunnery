use super::*;

impl BunneryApp {
    /// Kind of added library that holds this path, when the library gets a
    /// marker on gallery tiles.
    pub fn library_marker(&self, path: &std::path::Path) -> Option<LibraryKind> {
        library::kind_for(&self.libraries, path).filter(|kind| kind.has_marker())
    }

    /// Kind of added library that holds this path, including local libraries.
    pub fn library_kind(&self, path: &std::path::Path) -> Option<LibraryKind> {
        library::kind_for(&self.libraries, path)
    }

    /// Message for a missing file, with a hint to reconnect an external drive
    /// or network share when the path belongs to one.
    pub fn unavailable_message(&self, path: &std::path::Path) -> Option<String> {
        if path.exists() {
            return None;
        }
        let text = path.to_string_lossy();
        let network_path = text.starts_with("\\\\") || text.starts_with("//");
        match self.library_kind(path) {
            Some(LibraryKind::External) => Some(
                "The external drive is not connected. Reconnect the drive to view this item."
                    .to_string(),
            ),
            Some(LibraryKind::Network) => Some(
                "The network share is not available. Reconnect the network share to view this item."
                    .to_string(),
            ),
            Some(LibraryKind::Local) => Some(
                "This file is not available. It may have been moved or deleted.".to_string(),
            ),
            None if network_path => Some(
                "The network share is not available. Reconnect the network share to view this item."
                    .to_string(),
            ),
            None => Some(
                "This file is not available. Reconnect the drive or network share, or check that the file still exists."
                    .to_string(),
            ),
        }
    }

    /// Show the folder picker and add the chosen folders as libraries.
    pub fn add_libraries_from_dialog(&mut self, ctx: &Context) {
        match crate::import::pick_library_folders() {
            Ok(folders) if !folders.is_empty() => self.add_library_folders(ctx, folders),
            Ok(_) => {}
            Err(e) => self.settings_notice = Some(e),
        }
    }

    /// Add folders as libraries, save them, and refresh the index.
    pub fn add_library_folders(&mut self, ctx: &Context, folders: Vec<PathBuf>) {
        let mut added = 0usize;
        for folder in folders {
            if !folder.is_dir() {
                continue;
            }
            if self
                .roots
                .iter()
                .any(|root| util::path_key(root) == util::path_key(&folder))
            {
                continue;
            }
            let kind = library::detect_kind(&folder);
            let library = Library { path: folder, kind };
            if let Err(e) = self.store.add_library(&library) {
                crate::logging::warn(format!("could not save the library: {e}"));
                self.settings_notice = Some(format!("Could not save the library: {e}"));
                continue;
            }
            crate::logging::info(format!(
                "library added: {} ({})",
                library.path.display(),
                library.kind.label()
            ));
            self.libraries.push(library);
            added += 1;
        }
        if added == 0 {
            self.settings_notice = Some(
                "No new library was added. The folder may already be in the library.".to_string(),
            );
            return;
        }
        self.refresh_roots();
        self.update_offline_libraries();
        self.albums_dirty = true;
        self.settings_notice = Some(format!(
            "Added {added} {}. The index is updating.",
            if added == 1 { "library" } else { "libraries" }
        ));
        self.refresh_after_change(ctx);
    }

    /// Remove a library folder and refresh the index without its files.
    pub fn remove_library(&mut self, path: &std::path::Path, ctx: &Context) -> Result<(), String> {
        self.store.remove_library(path).map_err(|e| e.to_string())?;
        let key = util::path_key(path);
        // Close the viewer when it shows a photo from the removed library,
        // and leave an open album that belonged to the library.
        let viewer_removed = self.viewer.as_ref().is_some_and(|viewer| {
            self.viewer_photo_index(viewer)
                .and_then(|photo_index| self.photos.get(photo_index))
                .is_some_and(|photo| library::key_is_under(&util::path_key(&photo.path), path))
        });
        if viewer_removed {
            self.close_viewer();
            self.show_import_notice(
                ctx,
                "The library was removed. The open photo was closed.".to_string(),
            );
        }
        if self
            .open_album
            .as_ref()
            .is_some_and(|(folder, _)| library::key_is_under(folder, path))
        {
            self.open_album = None;
        }
        self.libraries
            .retain(|library| util::path_key(&library.path) != key);
        self.refresh_roots();
        self.update_offline_libraries();
        self.albums_dirty = true;
        self.refresh_after_change(ctx);
        crate::logging::info(format!("library removed: {}", path.display()));
        Ok(())
    }

    fn refresh_roots(&mut self) {
        self.roots = build_roots(&self.libraries);
    }

    /// Remember which added library folders are unavailable, for the sidebar status.
    pub(super) fn update_offline_libraries(&mut self) {
        self.offline_libraries = self
            .libraries
            .iter()
            .filter(|library| !library.path.is_dir())
            .map(|library| library.path.to_string_lossy().into_owned())
            .collect();
    }

    pub(super) fn poll_locations(&mut self, ctx: &Context) {
        let Some(rx) = &self.locations_rx else {
            return;
        };
        match rx.try_recv() {
            Ok((points, generation)) => {
                self.locations_rx = None;
                if generation == self.location_store.generation() {
                    let loaded = points.len();
                    for (key, point) in points {
                        self.locations.entry(key).or_insert(point);
                    }
                    crate::logging::info(format!(
                        "loaded {loaded} cached locations ({} ms)",
                        crate::logging::startup_ms()
                    ));
                    if self.with_location_only {
                        self.recompute_filter();
                    }
                    ctx.request_repaint();
                } else {
                    crate::logging::warn("ignored cached locations from an older database state");
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.locations_rx = None;
            }
        }
    }

    /// Clear the location database, then quickly read EXIF locations from the
    /// indexed files on local drives in the background.
    pub fn reset_location_database(&mut self, ctx: &Context) -> Result<(), String> {
        if self.location_scanning {
            return Err("A location scan is already running.".to_string());
        }
        // Invalidate any refresh that is in flight before the old rows are
        // cleared, so its result cannot be applied after this reset.
        self.location_store.begin_reset();
        self.locations.clear();
        self.recompute_filter();
        let mut files: Vec<crate::location::LocationFile> = Vec::new();
        for item in self.photos.iter().chain(self.videos.iter()) {
            if !crate::location::can_have_exif_location(&item.path) {
                continue;
            }
            if self.library_kind(&item.path) == Some(LibraryKind::Network)
                || crate::cloud::is_online_only(&item.path)
            {
                continue;
            }
            files.push((item.key(), item.path.clone(), item.date_modified, item.size));
        }
        let store = self.location_store.clone();
        self.start_location_scan(ctx, move |cancel| {
            crate::location::regenerate_locations(&store, &files, cancel)
        });
        crate::logging::info("maintenance: started to regenerate the location database");
        Ok(())
    }

    /// Walk all library folders (local, external and network) and read EXIF
    /// location data from the files in the background.
    pub fn scan_libraries_for_locations(&mut self, ctx: &Context) -> Result<(), String> {
        if self.location_scanning {
            return Err("A location scan is already running.".to_string());
        }
        let roots: Vec<PathBuf> = self
            .roots
            .iter()
            .filter(|root| root.is_dir())
            .cloned()
            .collect();
        if roots.is_empty() {
            return Err("There are no library folders to scan.".to_string());
        }
        let store = self.location_store.clone();
        self.start_location_scan(ctx, move |cancel| {
            crate::location::scan_libraries_and_apply(&store, &roots, cancel)
        });
        crate::logging::info("maintenance: started a location scan of library folders");
        Ok(())
    }

    fn start_location_scan<F>(&mut self, ctx: &Context, work: F)
    where
        F: FnOnce(&AtomicBool) -> crate::location::LocationScanDone + Send + 'static,
    {
        let cancel = Arc::new(AtomicBool::new(false));
        self.location_scan_cancel = Some(cancel.clone());
        let (tx, rx) = channel();
        self.location_rx = Some(rx);
        self.location_scanning = true;
        self.settings_notice = Some("Scanning for location data…".to_string());
        let thread_ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("bunnery-location-scan".to_string())
            .spawn(move || {
                let done = work(&cancel);
                let _ = tx.send(done);
                thread_ctx.request_repaint();
            });
        if let Err(e) = spawned {
            self.location_scanning = false;
            self.location_rx = None;
            self.location_scan_cancel = None;
            self.settings_notice = Some(format!("Could not start the location scan: {e}"));
        }
        ctx.request_repaint();
    }

    pub(super) fn poll_location_scan(&mut self, ctx: &Context) {
        let Some(rx) = &self.location_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(done) => {
                self.location_rx = None;
                self.location_scan_cancel = None;
                self.location_scanning = false;
                if done.generation == self.location_store.generation() {
                    crate::location::apply_location_points(
                        &mut self.locations,
                        done.replaces,
                        done.points,
                    );
                    self.recompute_filter();
                } else {
                    crate::logging::warn(
                        "ignored a location scan result from an older database state",
                    );
                }
                let message = match done.error {
                    Some(error) => error,
                    None => format!(
                        "Location scan finished: {} {} checked, {} {} found.",
                        util::format_count(done.scanned),
                        if done.scanned == 1 { "file" } else { "files" },
                        util::format_count(done.found),
                        if done.found == 1 {
                            "location"
                        } else {
                            "locations"
                        }
                    ),
                };
                crate::logging::info(message.clone());
                self.settings_notice = Some(message.clone());
                self.show_import_notice(ctx, message);
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.location_rx = None;
                self.location_scan_cancel = None;
                self.location_scanning = false;
            }
        }
    }
}
