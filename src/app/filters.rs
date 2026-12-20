use super::*;

impl BunneryApp {
    /// True when one item passes the active Filter options. The current time
    /// is passed in so hot loops can read the clock once.
    pub fn passes_filters_at(&self, photo: &Photo, is_video: bool, now_ms: i64) -> bool {
        if is_video && self.kind_filter == KindFilter::Photos {
            return false;
        }
        if !is_video && self.kind_filter == KindFilter::Videos {
            return false;
        }
        if !self.date_filter.matches(photo.timeline_time(), now_ms) {
            return false;
        }
        if self.favorites_only && self.rating_of(photo) != Rating::Favorite {
            return false;
        }
        if self.with_location_only && !self.locations.contains_key(&photo.key()) {
            return false;
        }
        match self.source_filter {
            SourceFilter::All => true,
            SourceFilter::Local => crate::cloud::provider_for(&photo.path).is_none(),
            SourceFilter::Cloud => crate::cloud::provider_for(&photo.path).is_some(),
        }
    }

    pub fn active_filter_count(&self) -> usize {
        let mut count = 0;
        if self.kind_filter != KindFilter::All {
            count += 1;
        }
        if self.date_filter != DateFilter::Any {
            count += 1;
        }
        if self.favorites_only {
            count += 1;
        }
        if self.with_location_only {
            count += 1;
        }
        if self.source_filter != SourceFilter::All {
            count += 1;
        }
        count
    }

    pub fn clear_filters(&mut self) {
        self.kind_filter = KindFilter::All;
        self.date_filter = DateFilter::Any;
        self.favorites_only = false;
        self.with_location_only = false;
        self.source_filter = SourceFilter::All;
    }

    /// Apply changed filter options and start again from the top of the grid.
    pub fn filter_changed(&mut self, ctx: &Context) {
        self.recompute_filter();
        self.scroll_generation += 1;
        self.scroll_to_top = true;
        self.timeline.reset(self.scroll_generation);
        ctx.request_repaint();
    }

    /// Apply changed view options (tile size or grid style) and save them.
    pub fn view_changed(&mut self, ctx: &Context) {
        self.layout = None;
        self.filter_generation += 1;
        self.store.set_meta(
            "view_mode",
            match self.view_mode {
                ViewMode::Square => "square",
                ViewMode::River => "river",
                ViewMode::Fill => "fill",
            },
        );
        self.store
            .set_meta("tile_size", &format!("{:.0}", self.tile_size));
        ctx.request_repaint();
    }

    /// Turn grouping of identical cloud and local files on or off.
    pub fn set_group_duplicates(&mut self, ctx: &Context, enabled: bool) {
        if self.group_duplicates == enabled {
            return;
        }
        self.group_duplicates = enabled;
        self.store
            .set_meta("group_duplicates", if enabled { "1" } else { "0" });
        self.layout = None;
        self.recompute_filter();
        ctx.request_repaint();
    }

    /// Cloud provider of a grouped item, or `None` when it is not grouped.
    pub fn duplicate_provider_for_key(&self, key: &str) -> Option<crate::cloud::CloudProvider> {
        if self.group_duplicates {
            self.duplicates
                .group_for_key(key)
                .map(|group| group.provider)
        } else {
            None
        }
    }

    /// Preferred local photo index for a duplicate member index.
    pub fn canonical_photo_index(&self, index: usize) -> usize {
        if !self.group_duplicates {
            return index;
        }
        let Some(photo) = self.photos.get(index) else {
            return index;
        };
        let key = photo.key();
        let canonical = self.duplicates.canonical_key(&key);
        if canonical == key {
            return index;
        }
        self.photos
            .iter()
            .position(|candidate| candidate.key() == canonical)
            .unwrap_or(index)
    }

    /// Preferred local video index for a duplicate member index.
    pub fn canonical_video_index(&self, index: usize) -> usize {
        if !self.group_duplicates {
            return index;
        }
        let Some(video) = self.videos.get(index) else {
            return index;
        };
        let key = video.key();
        let canonical = self.duplicates.canonical_key(&key);
        if canonical == key {
            return index;
        }
        self.videos
            .iter()
            .position(|candidate| candidate.key() == canonical)
            .unwrap_or(index)
    }

    /// Apply the active tab, the search query and the Filter options to the
    /// photo and video lists.
    pub fn recompute_filter(&mut self) {
        self.needs_refilter = false;
        self.filter_generation += 1;
        let query = self.query.trim().to_lowercase();
        self.filtered.clear();
        self.favorite_items.clear();
        self.album_items.clear();
        self.gallery_items.clear();
        match self.tab {
            Tab::Gallery => self.filtered.extend(0..self.photos.len()),
            Tab::Local => {
                for (index, photo) in self.photos.iter().enumerate() {
                    if crate::cloud::provider_for(&photo.path).is_none() {
                        self.filtered.push(index);
                    }
                }
            }
            Tab::Cloud => {
                for (index, photo) in self.photos.iter().enumerate() {
                    if crate::cloud::provider_for(&photo.path).is_some() {
                        self.filtered.push(index);
                    }
                }
            }
            Tab::Favorites => {
                for (index, photo) in self.photos.iter().enumerate() {
                    let key = photo.key();
                    let rating = self.ratings.get(&key).copied().unwrap_or_else(|| {
                        if self.icloud_favorites.contains(&key)
                            && !self.cleared_favorites.contains(&key)
                        {
                            Rating::Favorite
                        } else {
                            Rating::Unrated
                        }
                    });
                    if rating == Rating::Favorite {
                        self.filtered.push(index);
                    }
                }
            }
            Tab::Albums => {
                if let Some((folder, _)) = &self.open_album {
                    for (index, photo) in self.photos.iter().enumerate() {
                        let parent = photo.path.parent().map(util::path_key).unwrap_or_default();
                        if parent == *folder {
                            self.filtered.push(index);
                        }
                    }
                }
            }
            Tab::Videos | Tab::Map => {}
        }
        if !query.is_empty() {
            let photos = &self.photos;
            self.filtered
                .retain(|&index| item_matches_query(&photos[index], &query));
        }

        let now_ms = chrono::Local::now().timestamp_millis();
        let kind_photos = self.kind_filter != KindFilter::Videos;
        let kind_videos = self.kind_filter != KindFilter::Photos;
        let date_filter = self.date_filter;
        let favorites_only = self.favorites_only;
        let with_location_only = self.with_location_only;
        let source_filter = self.source_filter;

        let mut photo_indices = std::mem::take(&mut self.filtered);
        if !kind_photos {
            photo_indices.clear();
        } else {
            let photos = &self.photos;
            let ratings = &self.ratings;
            let icloud_favorites = &self.icloud_favorites;
            let cleared_favorites = &self.cleared_favorites;
            let locations = &self.locations;
            let needs_key = favorites_only || with_location_only;
            photo_indices.retain(|&index| {
                let photo = &photos[index];
                if !date_filter.matches(photo.timeline_time(), now_ms) {
                    return false;
                }
                if needs_key {
                    let key = photo.key();
                    if favorites_only {
                        let rating = ratings.get(&key).copied().unwrap_or_else(|| {
                            if icloud_favorites.contains(&key) && !cleared_favorites.contains(&key)
                            {
                                Rating::Favorite
                            } else {
                                Rating::Unrated
                            }
                        });
                        if rating != Rating::Favorite {
                            return false;
                        }
                    }
                    if with_location_only && !locations.contains_key(&key) {
                        return false;
                    }
                }
                match source_filter {
                    SourceFilter::All => true,
                    SourceFilter::Local => crate::cloud::provider_for(&photo.path).is_none(),
                    SourceFilter::Cloud => crate::cloud::provider_for(&photo.path).is_some(),
                }
            });
        }
        self.filtered = photo_indices;

        let include_videos = match self.tab {
            Tab::Gallery | Tab::Videos | Tab::Favorites => true,
            Tab::Albums => self.open_album.is_some(),
            _ => false,
        };
        let mut video_indices: Vec<usize> = Vec::new();
        if include_videos && kind_videos {
            let videos = &self.videos;
            let ratings = &self.ratings;
            let icloud_favorites = &self.icloud_favorites;
            let cleared_favorites = &self.cleared_favorites;
            let locations = &self.locations;
            let needs_favorite_key = self.tab == Tab::Favorites || favorites_only;
            let needs_key = needs_favorite_key || with_location_only;
            for (index, video) in videos.iter().enumerate() {
                if !query.is_empty() && !item_matches_query(video, &query) {
                    continue;
                }
                let key = if needs_key { Some(video.key()) } else { None };
                let is_favorite = if needs_favorite_key {
                    let key = key.as_deref().unwrap_or_default();
                    ratings.get(key).copied().unwrap_or_else(|| {
                        if icloud_favorites.contains(key) && !cleared_favorites.contains(key) {
                            Rating::Favorite
                        } else {
                            Rating::Unrated
                        }
                    }) == Rating::Favorite
                } else {
                    false
                };
                if self.tab == Tab::Favorites && !is_favorite {
                    continue;
                }
                if self.tab == Tab::Albums {
                    // An open album holds the videos in its folder only.
                    match &self.open_album {
                        Some((folder, _)) => {
                            let parent =
                                video.path.parent().map(util::path_key).unwrap_or_default();
                            if parent != *folder {
                                continue;
                            }
                        }
                        None => continue,
                    }
                }
                if !date_filter.matches(video.timeline_time(), now_ms) {
                    continue;
                }
                if favorites_only && !is_favorite {
                    continue;
                }
                if with_location_only
                    && !key
                        .as_deref()
                        .is_some_and(|key| locations.contains_key(key))
                {
                    continue;
                }
                let source_ok = match source_filter {
                    SourceFilter::All => true,
                    SourceFilter::Local => crate::cloud::provider_for(&video.path).is_none(),
                    SourceFilter::Cloud => crate::cloud::provider_for(&video.path).is_some(),
                };
                if !source_ok {
                    continue;
                }
                video_indices.push(index);
            }
        }
        self.filtered_videos = video_indices;

        // Group identical cloud/local files as one item. The preferred local
        // file replaces every matching cloud copy in the view.
        if self.group_duplicates && self.tab != Tab::Albums && !self.duplicates.is_empty() {
            let mut canonical_photos: HashMap<String, usize> = HashMap::new();
            for (index, photo) in self.photos.iter().enumerate() {
                let key = photo.key();
                if self.duplicates.is_canonical(&key) {
                    canonical_photos.insert(key, index);
                }
            }
            let mut canonical_videos: HashMap<String, usize> = HashMap::new();
            for (index, video) in self.videos.iter().enumerate() {
                let key = video.key();
                if self.duplicates.is_canonical(&key) {
                    canonical_videos.insert(key, index);
                }
            }
            let mut seen = HashSet::new();
            let mut collapsed_photos = Vec::with_capacity(self.filtered.len());
            for index in self.filtered.drain(..) {
                let key = self.photos[index].key();
                let canonical = self.duplicates.canonical_key(&key);
                let target = if canonical == key {
                    index
                } else {
                    canonical_photos.get(canonical).copied().unwrap_or(index)
                };
                if seen.insert(target) {
                    collapsed_photos.push(target);
                }
            }
            self.filtered = collapsed_photos;
            let mut seen = HashSet::new();
            let mut collapsed_videos = Vec::with_capacity(self.filtered_videos.len());
            for index in self.filtered_videos.drain(..) {
                let key = self.videos[index].key();
                let canonical = self.duplicates.canonical_key(&key);
                let target = if canonical == key {
                    index
                } else {
                    canonical_videos.get(canonical).copied().unwrap_or(index)
                };
                if seen.insert(target) {
                    collapsed_videos.push(target);
                }
            }
            self.filtered_videos = collapsed_videos;
        }

        let mixed_view = self.tab == Tab::Favorites
            || self.tab == Tab::Gallery
            || (self.tab == Tab::Albums && self.open_album.is_some());
        if mixed_view {
            let mut items: Vec<FavoriteItem> =
                Vec::with_capacity(self.filtered.len() + self.filtered_videos.len());
            items.extend(self.filtered.iter().map(|&i| FavoriteItem::Photo(i)));
            items.extend(self.filtered_videos.iter().map(|&i| FavoriteItem::Video(i)));
            let photos = &self.photos;
            let videos = &self.videos;
            items.sort_by(|a, b| {
                let time =
                    favorite_time(*b, photos, videos).cmp(&favorite_time(*a, photos, videos));
                if time != std::cmp::Ordering::Equal {
                    return time;
                }
                let a_name = favorite_file_name(*a, photos, videos);
                let b_name = favorite_file_name(*b, photos, videos);
                a_name
                    .chars()
                    .flat_map(char::to_lowercase)
                    .cmp(b_name.chars().flat_map(char::to_lowercase))
            });
            match self.tab {
                Tab::Favorites => self.favorite_items = items,
                Tab::Gallery => self.gallery_items = items,
                _ => self.album_items = items,
            }
        }
        let visible: HashSet<u64> = self.visible_item_ids().into_iter().collect();
        self.selected_ids.retain(|id| visible.contains(id));
        if self
            .selection_anchor
            .is_some_and(|id| !visible.contains(&id))
        {
            self.selection_anchor = None;
        }
        if self.selected_ids.is_empty() {
            self.touch_selection_mode = false;
        }
        if self
            .touch_tile_menu
            .is_some_and(|menu| !self.selected_ids.contains(&menu.tile_id))
        {
            self.touch_tile_menu = None;
        }
    }

    /// Ids of the items shown in the current gallery view, in display order.
    pub fn visible_item_ids(&self) -> Vec<u64> {
        let mixed = match self.tab {
            Tab::Gallery => Some(&self.gallery_items),
            Tab::Favorites => Some(&self.favorite_items),
            Tab::Albums if self.open_album.is_some() => Some(&self.album_items),
            _ => None,
        };
        if let Some(items) = mixed {
            return items
                .iter()
                .map(|item| match *item {
                    FavoriteItem::Photo(index) => self.photos[index].id(),
                    FavoriteItem::Video(index) => self.videos[index].id(),
                })
                .collect();
        }
        match self.tab {
            Tab::Videos => self
                .filtered_videos
                .iter()
                .map(|&index| self.videos[index].id())
                .collect(),
            Tab::Map => Vec::new(),
            _ => self
                .filtered
                .iter()
                .map(|&index| self.photos[index].id())
                .collect(),
        }
    }
}
