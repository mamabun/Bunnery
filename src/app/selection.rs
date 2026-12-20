use super::*;

impl BunneryApp {
    pub fn clear_selection(&mut self) {
        self.selected_ids.clear();
        self.selection_anchor = None;
        self.touch_selection_mode = false;
        self.touch_tile_menu = None;
        self.selection_drag = None;
    }

    /// Photos and videos that are selected in the current view. A grouped
    /// cloud item resolves to its preferred local file.
    pub fn selected_photos(&self) -> Vec<Photo> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut selected = Vec::new();
        for photo in self.photos.iter().chain(self.videos.iter()) {
            if !self.selected_ids.contains(&photo.id()) {
                continue;
            }
            let resolved = if self.group_duplicates {
                let key = photo.key();
                self.duplicates
                    .group_for_key(&key)
                    .and_then(|group| group.local_keys.first())
                    .and_then(|local_key| {
                        self.photos
                            .iter()
                            .chain(self.videos.iter())
                            .find(|candidate| candidate.key() == *local_key)
                    })
                    .unwrap_or(photo)
            } else {
                photo
            };
            if seen.insert(resolved.key()) {
                selected.push(resolved.clone());
            }
        }
        selected
    }

    /// Toggle one item in the selection, for Alt+click or Ctrl+click.
    pub fn toggle_select(&mut self, id: u64) {
        if !self.selected_ids.insert(id) {
            self.selected_ids.remove(&id);
        }
        self.selection_anchor = Some(id);
    }

    /// Select the range from the anchor to `id`, for Shift+click.
    pub fn select_range(&mut self, id: u64) {
        let order = self.visible_item_ids();
        let Some(target) = order.iter().position(|&item| item == id) else {
            self.selected_ids.clear();
            self.selected_ids.insert(id);
            self.selection_anchor = Some(id);
            return;
        };
        let anchor = self
            .selection_anchor
            .and_then(|anchor| order.iter().position(|&item| item == anchor));
        let Some(anchor) = anchor else {
            self.selected_ids.clear();
            self.selected_ids.insert(id);
            self.selection_anchor = Some(id);
            return;
        };
        let (start, end) = if anchor <= target {
            (anchor, target)
        } else {
            (target, anchor)
        };
        self.selected_ids.clear();
        self.selected_ids.extend(order[start..=end].iter().copied());
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(order[anchor]);
        }
    }

    /// Keep the current selection when it already holds the right-clicked
    /// item; otherwise select only that item.
    pub fn select_for_context(&mut self, id: u64) {
        let id = if self.group_duplicates {
            if let Some(index) = self.photos.iter().position(|photo| photo.id() == id) {
                let canonical = self.canonical_photo_index(index);
                self.photos[canonical].id()
            } else if let Some(index) = self.videos.iter().position(|video| video.id() == id) {
                let canonical = self.canonical_video_index(index);
                self.videos[canonical].id()
            } else {
                id
            }
        } else {
            id
        };
        if !self.selected_ids.contains(&id) {
            self.selected_ids.clear();
            self.selected_ids.insert(id);
            self.selection_anchor = Some(id);
        }
    }

    pub fn selection_all_local(&self) -> bool {
        let items = self.selected_photos();
        !items.is_empty()
            && items
                .iter()
                .all(|photo| crate::cloud::provider_for(&photo.path).is_none())
    }

    pub fn selection_all_local_files(&self) -> bool {
        let items = self.selected_photos();
        !items.is_empty()
            && items.iter().all(|photo| {
                crate::cloud::provider_for(&photo.path).is_none() && photo.path.is_file()
            })
    }

    /// True when every selected item has a file path on this PC, including
    /// cloud files stored in synced folders.
    pub fn selection_all_files(&self) -> bool {
        let items = self.selected_photos();
        !items.is_empty() && items.iter().all(|photo| photo.path.is_file())
    }

    fn selected_local_file_paths(&self) -> Vec<PathBuf> {
        self.selected_photos()
            .into_iter()
            .filter(|photo| {
                crate::cloud::provider_for(&photo.path).is_none() && photo.path.is_file()
            })
            .map(|photo| photo.path)
            .collect()
    }

    /// Selected items that can be copied or dragged as files. Cloud files in
    /// synced folders are included.
    pub fn selected_transfer_paths(&self) -> Vec<PathBuf> {
        self.selected_photos()
            .into_iter()
            .filter(|photo| photo.path.is_file())
            .map(|photo| photo.path)
            .collect()
    }

    /// Drag the selected files to another application with native Windows drag
    /// and drop.
    pub fn drag_selected_files(&mut self, ctx: &Context) {
        let paths = self.selected_transfer_paths();
        if paths.is_empty() {
            self.show_import_notice(
                ctx,
                "The selected items are not available as files on this PC.".to_string(),
            );
            return;
        }
        if let Err(e) = crate::file_ops::start_file_drag(&paths) {
            self.show_import_notice(ctx, format!("Could not drag the files: {e}"));
        }
    }

    /// Put the selected files on the Windows clipboard for Copy or Cut.
    pub fn context_copy_selected(&mut self, ctx: &Context, cut: bool) {
        let paths = if cut {
            self.selected_local_file_paths()
        } else {
            self.selected_transfer_paths()
        };
        if paths.is_empty() {
            let message = if cut {
                "Cut is available for files stored on this PC only.".to_string()
            } else {
                "The selected items are not available as files on this PC.".to_string()
            };
            self.show_import_notice(ctx, message);
            return;
        }
        match crate::file_ops::copy_paths_to_clipboard(&paths, cut) {
            Ok(()) => {
                let verb = if cut { "Cut" } else { "Copied" };
                self.show_import_notice(
                    ctx,
                    format!(
                        "{verb} {} {} to the clipboard.",
                        paths.len(),
                        if paths.len() == 1 { "item" } else { "items" }
                    ),
                );
            }
            Err(e) => self.show_import_notice(ctx, format!("Could not copy the files: {e}")),
        }
    }

    fn folder_is_indexed(&self, folder: &std::path::Path) -> bool {
        let key = util::path_key(folder);
        self.roots.iter().any(|root| {
            let root = util::path_key(root);
            key == root || key.starts_with(&format!("{root}\\"))
        })
    }

    /// Paste files from the Windows clipboard into the open album, or into the
    /// Pictures folder when no album is open.
    pub fn context_paste(&mut self, ctx: &Context) {
        let sources = match crate::file_ops::clipboard_file_paths() {
            Ok(paths) => paths,
            Err(e) => {
                self.show_import_notice(ctx, format!("Could not read the clipboard: {e}"));
                return;
            }
        };
        if sources.is_empty() {
            self.show_import_notice(ctx, "The clipboard does not contain files.".to_string());
            return;
        }
        let destination = if let Some((folder, _)) = &self.open_album {
            PathBuf::from(folder)
        } else if let Some(pictures) = import::pictures_dir() {
            pictures
        } else {
            self.show_import_notice(ctx, "Could not find your Pictures folder.".to_string());
            return;
        };
        if let Err(e) = std::fs::create_dir_all(&destination) {
            self.show_import_notice(ctx, format!("Could not create the folder: {e}"));
            return;
        }
        let cut = crate::file_ops::clipboard_is_cut();
        let mut pasted = Vec::new();
        let mut errors = Vec::new();
        let mut skipped = 0usize;
        let destination_key = util::path_key(&destination);
        for source in &sources {
            if !source.is_file() {
                skipped += 1;
                continue;
            }
            if cut
                && source
                    .parent()
                    .is_some_and(|parent| util::path_key(parent) == destination_key)
            {
                skipped += 1;
                continue;
            }
            let result = if cut {
                crate::file_ops::move_file(source, &destination)
            } else {
                crate::file_ops::copy_file(source, &destination)
            };
            match result {
                Ok(path) => pasted.push(path),
                Err(e) => errors.push(format!(
                    "{}: {e}",
                    source
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                )),
            }
        }
        if !pasted.is_empty() && self.folder_is_indexed(&destination) {
            self.start_refresh_with_imports(ctx, pasted.clone());
        }
        let mut message = if !pasted.is_empty() {
            format!(
                "{} {} {} to {}.",
                if cut { "Moved" } else { "Pasted" },
                pasted.len(),
                if pasted.len() == 1 { "item" } else { "items" },
                destination.display()
            )
        } else if let Some(first) = errors.first() {
            format!("Paste failed: {first}")
        } else {
            "No files were pasted.".to_string()
        };
        if skipped > 0 {
            message.push_str(&format!(" Skipped {skipped}."));
        }
        if !errors.is_empty() {
            crate::logging::warn(format!("paste: {}", errors[0]));
        }
        self.show_import_notice(ctx, message);
    }

    /// Copy the selected original files into a folder chosen by the user.
    pub fn context_export_selected(&mut self, ctx: &Context) {
        let paths = self.selected_local_file_paths();
        if paths.is_empty() {
            self.show_import_notice(
                ctx,
                "The selected items are not files stored on this PC.".to_string(),
            );
            return;
        }
        let folder = match import::pick_export_folder() {
            Ok(Some(folder)) => folder,
            Ok(None) => return,
            Err(e) => {
                self.show_import_notice(ctx, format!("Could not choose the export folder: {e}"));
                return;
            }
        };
        if let Err(e) = std::fs::create_dir_all(&folder) {
            self.show_import_notice(ctx, format!("Could not create the export folder: {e}"));
            return;
        }
        let mut exported = Vec::new();
        let mut errors = Vec::new();
        for source in &paths {
            match crate::file_ops::copy_file(source, &folder) {
                Ok(path) => exported.push(path),
                Err(e) => errors.push(format!(
                    "{}: {e}",
                    source
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                )),
            }
        }
        if !exported.is_empty() && self.folder_is_indexed(&folder) {
            self.start_refresh_with_imports(ctx, exported.clone());
        }
        let message = if !exported.is_empty() {
            format!(
                "Exported {} {} to {}.",
                exported.len(),
                if exported.len() == 1 { "item" } else { "items" },
                folder.display()
            )
        } else if let Some(first) = errors.first() {
            format!("Export failed: {first}")
        } else {
            "No files were exported.".to_string()
        };
        if !errors.is_empty() {
            crate::logging::warn(format!("export: {}", errors[0]));
        }
        self.show_import_notice(ctx, message);
    }

    /// Open the delete confirmation dialog for the selected local files.
    pub fn request_delete_selected(&mut self, ctx: &Context) {
        let photos = self.selected_photos();
        if photos.is_empty() {
            return;
        }
        if photos
            .iter()
            .any(|photo| crate::cloud::provider_for(&photo.path).is_some())
        {
            self.show_import_notice(
                ctx,
                "Delete is available for files stored on this PC only.".to_string(),
            );
            return;
        }
        self.delete_confirm = Some(DeleteConfirmState {
            photos,
            delete_from_disk: false,
        });
    }

    /// Remove selected items from the gallery, and optionally move their files
    /// to the Recycle Bin. Returns after the confirmation dialog is accepted.
    pub fn confirm_delete_selected(&mut self, ctx: &Context, delete_from_disk: bool) {
        let Some(state) = self.delete_confirm.take() else {
            return;
        };
        let mut removed_keys: HashSet<String> = HashSet::new();
        let mut hidden_keys: Vec<String> = Vec::new();
        let mut disk_keys: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        for photo in &state.photos {
            let key = photo.key();
            if delete_from_disk {
                if let Err(e) = crate::file_ops::move_to_recycle_bin(&photo.path) {
                    errors.push(format!("{}: {e}", photo.file_name()));
                    continue;
                }
                disk_keys.push(key.clone());
            } else {
                hidden_keys.push(key.clone());
            }
            removed_keys.insert(key);
        }
        if !hidden_keys.is_empty() {
            for key in &hidden_keys {
                self.hidden.insert(key.clone());
            }
            if let Err(e) = self.store.hide_keys(&hidden_keys) {
                crate::logging::warn(format!("could not save hidden items: {e}"));
            }
        }
        if !disk_keys.is_empty()
            && let Err(e) = self.store.remove_entries(&disk_keys)
        {
            crate::logging::warn(format!("could not remove index entries: {e}"));
        }
        let removed = state
            .photos
            .iter()
            .filter(|photo| removed_keys.contains(&photo.key()))
            .collect::<Vec<_>>();
        let removed_ids: HashSet<u64> = removed.iter().map(|photo| photo.id()).collect();
        if !removed_ids.is_empty() {
            self.map.dismiss_bubble();
            self.photos
                .retain(|photo| !removed_keys.contains(&photo.key()));
            self.videos
                .retain(|photo| !removed_keys.contains(&photo.key()));
            self.thumb_textures
                .retain(|id, _| !removed_ids.contains(id));
            self.thumb_failed.retain(|id| !removed_ids.contains(id));
            self.thumb_cloud.retain(|id| !removed_ids.contains(id));
            self.thumb_cloud_failed
                .retain(|id| !removed_ids.contains(id));
            self.duplicates.retain_present(
                &self
                    .photos
                    .iter()
                    .chain(self.videos.iter())
                    .map(Photo::key)
                    .collect(),
            );
            self.selected_ids.retain(|id| !removed_ids.contains(id));
            if self
                .selection_anchor
                .is_some_and(|id| removed_ids.contains(&id))
            {
                self.selection_anchor = None;
            }
            self.layout = None;
            self.albums_dirty = true;
            self.recompute_filter();
            self.prune_thumbnails_now();
        }
        let count = removed.len();
        let message = if errors.is_empty() {
            if delete_from_disk {
                format!(
                    "Moved {count} {} to the Recycle Bin.",
                    if count == 1 { "file" } else { "files" }
                )
            } else {
                format!(
                    "Removed {count} {} from the gallery.",
                    if count == 1 { "item" } else { "items" }
                )
            }
        } else {
            crate::logging::warn(format!("delete: {}", errors[0]));
            format!(
                "Removed {count} {}; {} could not be deleted: {}",
                if count == 1 { "item" } else { "items" },
                errors.len(),
                errors[0]
            )
        };
        self.show_import_notice(ctx, message);
        ctx.request_repaint();
    }

    pub(super) fn prune_thumbnails_now(&self) {
        let live: HashMap<String, (i64, u64)> = self
            .photos
            .iter()
            .chain(self.videos.iter())
            .map(|item| (item.key(), (item.date_modified, item.size)))
            .collect();
        self.thumbs.prune_cache(live);
    }

    pub fn set_tab(&mut self, tab: Tab) {
        if self.tab == tab && self.open_album.is_none() {
            return;
        }
        if tab != Tab::Map {
            self.map.dismiss_bubble();
        }
        self.clear_selection();
        self.tab = tab;
        self.open_album = None;
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        self.recompute_filter();
        self.scroll_generation += 1;
        self.scroll_to_top = true;
        self.timeline.reset(self.scroll_generation);
    }

    pub fn open_album(&mut self, key: String, name: String) {
        self.clear_selection();
        self.tab = Tab::Albums;
        self.open_album = Some((key, name));
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        self.recompute_filter();
        self.scroll_generation += 1;
        self.scroll_to_top = true;
        self.timeline.reset(self.scroll_generation);
    }

    pub fn close_album(&mut self) {
        self.clear_selection();
        self.open_album = None;
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        self.recompute_filter();
        self.scroll_generation += 1;
        self.scroll_to_top = true;
        self.timeline.reset(self.scroll_generation);
    }

    fn raw_rating_of_key(&self, key: &str) -> Rating {
        if let Some(&rating) = self.ratings.get(key) {
            return rating;
        }
        // iCloud Photos keeps favorites in its own database, not in the file.
        if self.icloud_favorites.contains(key) && !self.cleared_favorites.contains(key) {
            return Rating::Favorite;
        }
        Rating::Unrated
    }

    pub fn rating_of(&self, photo: &Photo) -> Rating {
        let key = photo.key();
        if self.group_duplicates
            && let Some(group) = self.duplicates.group_for_key(&key)
        {
            let mut fallback = Rating::Unrated;
            for member in group.all_keys() {
                let rating = self.raw_rating_of_key(member);
                if rating == Rating::Favorite {
                    return Rating::Favorite;
                }
                if rating != Rating::Unrated && fallback == Rating::Unrated {
                    fallback = rating;
                }
            }
            return fallback;
        }
        self.raw_rating_of_key(&key)
    }

    /// Mark the photo shown in the viewer as a favorite, or remove the rating.
    pub fn toggle_favorite_current(&mut self) {
        let Some(photo_index) = self
            .viewer
            .as_ref()
            .and_then(|v| self.viewer_photo_index(v))
        else {
            return;
        };
        let current = self.rating_of(&self.photos[photo_index]);
        let next = if current == Rating::Favorite {
            Rating::Unrated
        } else {
            Rating::Favorite
        };
        self.set_rating_current(next);
    }

    /// Mark the photo shown in the viewer as disliked, or remove the rating.
    pub fn toggle_dislike_current(&mut self) {
        let Some(photo_index) = self
            .viewer
            .as_ref()
            .and_then(|v| self.viewer_photo_index(v))
        else {
            return;
        };
        let current = self.rating_of(&self.photos[photo_index]);
        let next = if current == Rating::Disliked {
            Rating::Unrated
        } else {
            Rating::Disliked
        };
        self.set_rating_current(next);
    }

    /// Save a rating for the photo shown in the viewer. Local JPEG/TIFF photos
    /// keep it in EXIF; cloud photos and other formats keep it in the local
    /// database.
    fn set_rating_current(&mut self, rating: Rating) {
        let Some(photo_index) = self
            .viewer
            .as_ref()
            .and_then(|v| self.viewer_photo_index(v))
        else {
            return;
        };
        let photo = self.photos[photo_index].clone();
        let key = photo.key();
        let is_local = crate::cloud::provider_for(&photo.path).is_none();
        let exif_path =
            (is_local && crate::rating::supports_exif(&photo.path)).then_some(photo.path.as_path());
        self.store_rating(&key, rating, exif_path);
    }

    /// Mark a video as a favorite, or remove the rating. Videos have no EXIF
    /// rating tag, so the rating is kept in the local database.
    pub fn toggle_video_favorite(&mut self, video_index: usize) {
        let Some(video) = self.videos.get(video_index) else {
            return;
        };
        let current = self.rating_of(video);
        let next = if current == Rating::Favorite {
            Rating::Unrated
        } else {
            Rating::Favorite
        };
        let key = video.key();
        self.store_rating(&key, next, None);
        if self.tab == Tab::Favorites || self.favorites_only {
            self.recompute_filter();
        }
    }

    fn store_rating(&mut self, key: &str, rating: Rating, exif_path: Option<&std::path::Path>) {
        let keys: Vec<String> = if self.group_duplicates {
            self.duplicates
                .group_for_key(key)
                .map(|group| group.all_keys().cloned().collect())
                .unwrap_or_else(|| vec![key.to_string()])
        } else {
            vec![key.to_string()]
        };
        for member in keys {
            let member_exif_path = (member == key).then_some(exif_path).flatten();
            self.store_rating_key(&member, rating, member_exif_path);
        }
    }

    fn store_rating_key(&mut self, key: &str, rating: Rating, exif_path: Option<&std::path::Path>) {
        if let Some(path) = exif_path
            && let Err(e) = crate::rating::write_rating(path, rating)
        {
            crate::logging::warn(format!(
                "could not write the rating to {}: {e}",
                path.display()
            ));
        }
        if rating == Rating::Unrated {
            self.ratings.remove(key);
        } else {
            self.ratings.insert(key.to_string(), rating);
        }
        self.store.set_rating(key, rating);
        // Removing a favorite that comes from iCloud is a local change only;
        // remember it so the iCloud flag does not bring it back on refresh.
        if self.icloud_favorites.contains(key) {
            let cleared = rating == Rating::Unrated;
            if cleared {
                self.cleared_favorites.insert(key.to_string());
            } else {
                self.cleared_favorites.remove(key);
            }
            self.store.set_cleared(key, cleared);
        }
    }
}
