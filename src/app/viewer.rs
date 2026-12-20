use super::*;

const MAX_VIEWER_TEXTURES: usize = 3;
const MAX_VIEWER_TEXTURE_BYTES: usize = 80 * 1024 * 1024;

/// Stable identity of one viewer playlist entry across an index refresh.
#[derive(Clone, Copy)]
pub(super) enum ViewerKey {
    Photo(u64),
    Video(u64),
}

/// Playlist, position, swipe, and slide state shared by both viewers.
pub struct ViewerNavigation {
    /// Items the viewer can step through.
    pub playlist: Vec<ViewerItem>,
    /// Position in the viewer's photo and video list.
    pub pos: usize,
    /// Swipe gesture state.
    pub swipe: SwipeState,
    /// Slide animation after moving to another item.
    pub slide: SlideState,
}

impl ViewerNavigation {
    pub fn new(playlist: Vec<ViewerItem>, pos: usize, slide_dir: f32) -> Self {
        Self {
            playlist,
            pos,
            swipe: SwipeState::default(),
            slide: SlideState::new(slide_dir),
        }
    }

    pub fn current(&self) -> Option<ViewerItem> {
        self.playlist.get(self.pos).copied()
    }

    /// Clamp the position to the playlist and return the current entry.
    pub fn current_clamped(&mut self) -> Option<ViewerItem> {
        if self.playlist.is_empty() {
            return None;
        }
        self.pos = self.pos.min(self.playlist.len() - 1);
        self.playlist.get(self.pos).copied()
    }

    /// Select a new item in this viewer and start a new swipe and slide transition.
    pub fn go_to(&mut self, pos: usize, slide_dir: f32) {
        self.pos = pos;
        self.swipe = SwipeState::default();
        self.slide.start(slide_dir);
    }

    /// Build navigation for another item in the same playlist, as when a
    /// transition switches between the photo and video viewers.
    pub fn for_step(&self, pos: usize, slide_dir: f32) -> Self {
        Self::new(self.playlist.clone(), pos, slide_dir)
    }

    /// Replace the playlist after an index refresh while keeping navigation state.
    pub fn replace(&mut self, playlist: Vec<ViewerItem>, pos: usize) {
        self.playlist = playlist;
        self.pos = pos;
    }
}

pub struct ViewerState {
    pub nav: ViewerNavigation,
    pub current_id: u64,
    /// 1.0 means "fit to window".
    pub zoom: f32,
    pub pan: egui::Vec2,
    pub loading: bool,
    /// Cloud service the photo is being downloaded from, if any.
    pub downloading: Option<crate::cloud::CloudProvider>,
    pub error: Option<String>,
    /// EXIF fields read for the current photo, when the file is available.
    pub exif: Option<crate::exif_info::ExifInfo>,
    /// Develop adjustments for the current photo, when it is a RAW file.
    pub raw: Option<crate::raw_develop::RawAdjustments>,
    /// Last RAW export result shown in the develop panel.
    pub raw_status: Option<String>,
    /// True while the RAW develop panel shows the original preview.
    pub raw_show_original: bool,
    /// True while the left RAW develop panel is open.
    pub left_panel_open: bool,
    /// True while the right info panel is open.
    pub right_panel_open: bool,
    /// Drawing edits for the current photo while the Edit panel is open.
    pub edit: Option<crate::image_edit::EditState>,
    /// Last image edit result shown in the edit panel.
    pub edit_status: Option<String>,
    /// True while the base image for the Edit panel is loading.
    pub edit_loading: bool,
    /// True when the Edit panel could not load its base image.
    pub edit_failed: bool,
    /// Saved strokes kept while the Edit panel is closed.
    pub edit_strokes: Vec<crate::image_edit::EditStroke>,
    /// Brush tool and color kept while the Edit panel is closed.
    pub edit_tool: crate::image_edit::EditTool,
    pub edit_color: [u8; 3],
    pub wheel_acc: f32,
    pub wheel_scroll_last: f64,
    pub wheel_lock: bool,
}

/// Feedback shown over the video after a play or pause click.
#[derive(Clone, Copy)]
pub struct VideoClickFeedback {
    pub started: f64,
    pub show_pause: bool,
}

/// Playback options kept while a photo is open between two videos.
#[derive(Clone, Copy)]
pub(super) struct VideoPlaybackPrefs {
    shuffle: bool,
    repeat: bool,
    volume: f32,
    muted: bool,
}

impl Default for VideoPlaybackPrefs {
    fn default() -> Self {
        Self {
            shuffle: false,
            repeat: false,
            volume: 1.0,
            muted: false,
        }
    }
}

/// A video open in Bunnery's own player.
pub struct VideoViewerState {
    pub nav: ViewerNavigation,
    pub player: crate::video::VideoPlayer,
    pub texture: Option<TextureHandle>,
    pub status: crate::video::VideoStatus,
    pub fullscreen: bool,
    pub shuffle: bool,
    pub repeat: bool,
    pub was_ended: bool,
    /// Time of the last mouse or keyboard input, for hiding the controls.
    pub last_activity: f64,
    pub menu_open: bool,
    pub show_info: bool,
    pub seek_dragging: bool,
    pub volume_dragging: bool,
    pub click_feedback: Option<VideoClickFeedback>,
}

impl VideoViewerState {
    fn playback_prefs(&self) -> VideoPlaybackPrefs {
        let status = self.player.status();
        VideoPlaybackPrefs {
            shuffle: self.shuffle,
            repeat: self.repeat,
            volume: status.volume,
            muted: status.muted,
        }
    }
}

impl BunneryApp {
    /// Open a video inside Bunnery, using the current view as its playlist.
    pub fn open_video_viewer(&mut self, ctx: &Context, video_index: usize) {
        let video_index = self.canonical_video_index(video_index);
        let Some(video) = self.videos.get(video_index).cloned() else {
            return;
        };
        if let Some(message) = self.unavailable_message(&video.path) {
            self.show_import_notice(ctx, message);
            return;
        }
        self.open_current_view_item(ctx, ViewerItem::Video(video_index));
    }

    /// Open a photo from a tile or context menu.
    pub fn open_photo_index(&mut self, ctx: &Context, photo_index: usize) {
        let photo_index = self.canonical_photo_index(photo_index);
        if photo_index >= self.photos.len() {
            return;
        }
        self.open_current_view_item(ctx, ViewerItem::Photo(photo_index));
    }

    fn open_current_view_item(&mut self, ctx: &Context, target: ViewerItem) {
        let target = self.canonical_viewer_entry(target);
        let playlist = self.current_view_playlist();
        let (playlist, pos) = match playlist.iter().position(|&entry| entry == target) {
            Some(pos) => (playlist, pos),
            None => (vec![target], 0),
        };
        self.open_media_resolved(ctx, ViewerNavigation::new(playlist, pos, 0.0));
    }

    /// Open the viewer on a mixed photo and video playlist.
    pub fn open_viewer_playlist(&mut self, ctx: &Context, playlist: Vec<ViewerItem>, pos: usize) {
        let Some((playlist, pos)) = self.canonical_viewer_playlist(playlist, pos) else {
            return;
        };
        self.open_media_resolved(ctx, ViewerNavigation::new(playlist, pos, 0.0));
    }

    fn open_media_resolved(&mut self, ctx: &Context, nav: ViewerNavigation) {
        match nav.current() {
            Some(ViewerItem::Photo(photo_index)) => {
                self.open_viewer_resolved(ctx, nav, photo_index);
            }
            Some(ViewerItem::Video(video_index)) => {
                self.open_video_resolved(ctx, nav, video_index);
            }
            None => {}
        }
    }

    fn open_video_resolved(&mut self, ctx: &Context, nav: ViewerNavigation, video_index: usize) {
        let Some(video) = self.videos.get(video_index).cloned() else {
            return;
        };
        if let Some(message) = self.unavailable_message(&video.path) {
            self.show_import_notice(ctx, message);
            return;
        }
        if self.viewer.is_some() {
            self.close_viewer();
        }
        self.settings_open = false;
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        let (prev_fullscreen, prefs) = match self.video_viewer.take() {
            Some(old) => {
                let prefs = old.playback_prefs();
                self.video_prefs = prefs;
                (old.fullscreen, prefs)
            }
            None => (false, self.video_prefs),
        };
        let player = crate::video::VideoPlayer::open(video.path.clone(), ctx.clone());
        player.set_volume(prefs.volume);
        player.set_muted(prefs.muted);
        let status = player.status();
        let now = ctx.input(|i| i.time);
        self.video_viewer = Some(VideoViewerState {
            nav,
            player,
            texture: None,
            status,
            fullscreen: prev_fullscreen,
            shuffle: prefs.shuffle,
            repeat: prefs.repeat,
            was_ended: false,
            last_activity: now,
            menu_open: false,
            show_info: false,
            seek_dragging: false,
            volume_dragging: false,
            click_feedback: None,
        });
        ctx.request_repaint();
    }

    pub fn step_video_viewer(&mut self, ctx: &Context, delta: i32) {
        if delta == 0 {
            return;
        }
        let Some(viewer) = self.video_viewer.as_ref() else {
            return;
        };
        let len = viewer.nav.playlist.len();
        if len == 0 {
            return;
        }
        let pos = viewer.nav.pos;
        let direction = delta.signum() as i64;
        let linear_step = |pos: usize, wrap: bool| -> Option<usize> {
            let raw = pos as i64 + direction;
            if raw < 0 {
                wrap.then_some(len - 1)
            } else if raw as usize >= len {
                wrap.then_some(0)
            } else {
                Some(raw as usize)
            }
        };
        let mut target = if viewer.shuffle && len > 1 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as usize + d.as_secs() as usize)
                .unwrap_or(0);
            let mut next = nanos.wrapping_mul(1_103_515_245).wrapping_add(12_345) % len;
            if next == pos {
                next = (next + 1) % len;
            }
            next
        } else {
            let Some(target) = linear_step(pos, viewer.repeat) else {
                return;
            };
            target
        };
        // Skip missing videos instead of stopping navigation on them.
        for _ in 0..len {
            if self.viewer_entry_available(viewer.nav.playlist[target]) {
                break;
            }
            let next = if viewer.shuffle && len > 1 {
                (target + 1) % len
            } else {
                let Some(next) = linear_step(target, viewer.repeat) else {
                    return;
                };
                next
            };
            if next == pos {
                return;
            }
            target = next;
        }
        if target == pos || !self.viewer_entry_available(viewer.nav.playlist[target]) {
            return;
        }
        let nav = viewer.nav.for_step(target, direction as f32);
        self.open_media_resolved(ctx, nav);
    }

    pub fn close_video_viewer(&mut self, ctx: &Context) {
        if let Some(viewer) = self.video_viewer.take() {
            self.video_prefs = viewer.playback_prefs();
            if viewer.fullscreen {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
        }
        ctx.request_repaint();
    }

    pub fn toggle_video_favorite_current(&mut self) {
        let key = {
            let Some(viewer) = self.video_viewer.as_ref() else {
                return;
            };
            let Some(ViewerItem::Video(index)) = viewer.nav.current() else {
                return;
            };
            self.videos.get(index).map(|video| video.key())
        };
        if let Some(key) = key
            && let Some(index) = self.videos.iter().position(|item| item.key() == key)
        {
            self.toggle_video_favorite(index);
        }
    }

    pub fn poll_video_viewer(&mut self, ctx: &Context) {
        let Some(viewer) = self.video_viewer.as_mut() else {
            return;
        };
        viewer.status = viewer.player.status();
        let just_ended = viewer.status.ended && !viewer.was_ended;
        viewer.was_ended = viewer.status.ended;
        if just_ended && viewer.repeat && viewer.status.error.is_none() {
            viewer.player.toggle_play();
            viewer.status = viewer.player.status();
            viewer.was_ended = false;
        }
        if let Some(frame) = viewer.player.take_frame() {
            if let Some(texture) = viewer.texture.as_mut() {
                texture.set(frame, TextureOptions::LINEAR);
            } else {
                viewer.texture =
                    Some(ctx.load_texture("video-frame", frame, TextureOptions::LINEAR));
            }
        }
        if viewer.status.playing {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }

    /// Photo index under the viewer position for the current viewer list.
    pub(super) fn viewer_photo_index(&self, viewer: &ViewerState) -> Option<usize> {
        match viewer.nav.current()? {
            ViewerItem::Photo(index) if index < self.photos.len() => Some(index),
            _ => None,
        }
    }

    pub(super) fn viewer_nav_snapshot(
        &self,
        nav: &ViewerNavigation,
    ) -> (Vec<ViewerKey>, Option<ViewerKey>) {
        let current = nav.current().and_then(|entry| self.viewer_entry_key(entry));
        (self.viewer_playlist_keys(&nav.playlist), current)
    }

    pub(super) fn viewer_photo_index_for_id(&self, id: u64) -> Option<usize> {
        self.viewer
            .as_ref()
            .filter(|viewer| viewer.current_id == id)
            .and_then(|viewer| self.viewer_photo_index(viewer))
    }

    fn viewer_entry_key(&self, entry: ViewerItem) -> Option<ViewerKey> {
        match entry {
            ViewerItem::Photo(index) => self
                .photos
                .get(index)
                .map(|photo| ViewerKey::Photo(photo.id())),
            ViewerItem::Video(index) => self
                .videos
                .get(index)
                .map(|video| ViewerKey::Video(video.id())),
        }
    }

    fn viewer_playlist_keys(&self, playlist: &[ViewerItem]) -> Vec<ViewerKey> {
        playlist
            .iter()
            .filter_map(|&entry| self.viewer_entry_key(entry))
            .collect()
    }

    /// Rebuild a viewer playlist and current position after the index changes.
    pub(super) fn restore_viewer_state(
        &self,
        keys: &[ViewerKey],
        current: Option<ViewerKey>,
    ) -> Option<(Vec<ViewerItem>, usize)> {
        let photo_by_id: HashMap<u64, usize> = self
            .photos
            .iter()
            .enumerate()
            .map(|(index, photo)| (photo.id(), index))
            .collect();
        let video_by_id: HashMap<u64, usize> = self
            .videos
            .iter()
            .enumerate()
            .map(|(index, video)| (video.id(), index))
            .collect();
        let restore = |key: ViewerKey| match key {
            ViewerKey::Photo(id) => photo_by_id
                .get(&id)
                .map(|&index| ViewerItem::Photo(self.canonical_photo_index(index))),
            ViewerKey::Video(id) => video_by_id
                .get(&id)
                .map(|&index| ViewerItem::Video(self.canonical_video_index(index))),
        };
        let target = restore(current?)?;
        let mut seen = HashSet::new();
        let playlist: Vec<ViewerItem> = keys
            .iter()
            .filter_map(|&key| restore(key))
            .filter(|entry| !self.group_duplicates || seen.insert(*entry))
            .collect();
        let pos = playlist.iter().position(|&entry| entry == target)?;
        Some((playlist, pos))
    }

    fn current_view_playlist(&self) -> Vec<ViewerItem> {
        let mixed: Option<&[FavoriteItem]> = match self.tab {
            Tab::Gallery => Some(&self.gallery_items),
            Tab::Favorites => Some(&self.favorite_items),
            Tab::Albums if self.open_album.is_some() => Some(&self.album_items),
            _ => None,
        };
        if let Some(items) = mixed {
            return items.to_vec();
        }
        if self.tab == Tab::Videos {
            return self
                .filtered_videos
                .iter()
                .map(|&index| ViewerItem::Video(index))
                .collect();
        }
        self.filtered
            .iter()
            .map(|&index| ViewerItem::Photo(index))
            .collect()
    }

    fn canonical_viewer_entry(&self, entry: ViewerItem) -> ViewerItem {
        match entry {
            ViewerItem::Photo(index) => ViewerItem::Photo(self.canonical_photo_index(index)),
            ViewerItem::Video(index) => ViewerItem::Video(self.canonical_video_index(index)),
        }
    }

    /// True when navigation can open this entry. Photos always open and show
    /// their own missing-file message; videos need an available file.
    fn viewer_entry_available(&self, entry: ViewerItem) -> bool {
        match entry {
            ViewerItem::Photo(index) => index < self.photos.len(),
            ViewerItem::Video(index) => self
                .videos
                .get(index)
                .is_some_and(|video| self.unavailable_message(&video.path).is_none()),
        }
    }

    fn canonical_viewer_playlist(
        &self,
        mut playlist: Vec<ViewerItem>,
        pos: usize,
    ) -> Option<(Vec<ViewerItem>, usize)> {
        let clicked = *playlist.get(pos)?;
        if !self.group_duplicates {
            return Some((playlist, pos));
        }
        let clicked = self.canonical_viewer_entry(clicked);
        let mut seen = HashSet::new();
        playlist = playlist
            .into_iter()
            .map(|entry| self.canonical_viewer_entry(entry))
            .filter(|entry| seen.insert(*entry))
            .collect();
        let pos = playlist.iter().position(|&entry| entry == clicked)?;
        Some((playlist, pos))
    }

    fn open_viewer_resolved(&mut self, ctx: &Context, nav: ViewerNavigation, photo_index: usize) {
        if photo_index >= self.photos.len() {
            return;
        }
        if self.video_viewer.is_some() {
            self.close_video_viewer(ctx);
        }
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        let photo = self.photos[photo_index].clone();
        // Read the EXIF rating again when a local photo opens, in case another
        // app changed it since the last refresh.
        if crate::cloud::provider_for(&photo.path).is_none()
            && crate::rating::supports_exif(&photo.path)
        {
            let rating = crate::rating::read_rating(&photo.path);
            let key = photo.key();
            if rating == Rating::Unrated {
                self.ratings.remove(&key);
            } else {
                self.ratings.insert(key.clone(), rating);
            }
            self.store.set_rating(&key, rating);
        }
        let id = photo.id();
        self.viewer = Some(ViewerState {
            nav,
            current_id: id,
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
            loading: false,
            downloading: None,
            error: None,
            exif: None,
            raw: None,
            raw_status: None,
            raw_show_original: false,
            left_panel_open: util::is_raw_path(&photo.path),
            right_panel_open: true,
            edit: None,
            edit_status: None,
            edit_loading: false,
            edit_failed: false,
            edit_strokes: Vec::new(),
            edit_tool: crate::image_edit::EditTool::Pen,
            edit_color: [255, 64, 64],
            wheel_acc: 0.0,
            wheel_scroll_last: 0.0,
            wheel_lock: false,
        });
        self.edit_base = None;
        self.ensure_viewer_image(ctx);
    }

    /// Drop a cached texture that contains drawing edits. Without this, the
    /// edited image can reappear after the edits themselves are discarded.
    fn discard_edited_texture(&mut self) {
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        let edited = viewer.edit.as_ref().is_some_and(|edit| edit.has_edits())
            || !viewer.edit_strokes.is_empty();
        if !edited {
            return;
        }
        let id = viewer.current_id;
        self.viewer_textures.remove(&id);
        self.viewer_lru.retain(|&x| x != id);
    }

    pub fn close_viewer(&mut self) {
        self.discard_edited_texture();
        self.viewer = None;
        self.raw_base = None;
        self.edit_base = None;
        // Favorites may have changed while the viewer was open.
        if self.tab == Tab::Favorites || self.favorites_only {
            self.recompute_filter();
        }
    }

    fn ensure_viewer_image(&mut self, ctx: &Context) {
        let photo_index = self
            .viewer
            .as_ref()
            .and_then(|viewer| self.viewer_photo_index(viewer));
        let unavailable = photo_index
            .and_then(|photo_index| self.photos.get(photo_index))
            .and_then(|photo| self.unavailable_message(&photo.path));
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        let Some(photo_index) = photo_index else {
            return;
        };
        let photo = &self.photos[photo_index];
        let id = photo.id();
        let same = viewer.current_id == id;
        viewer.current_id = id;
        if viewer.exif.is_none() && !crate::cloud::is_online_only(&photo.path) {
            viewer.exif = Some(crate::exif_info::read(&photo.path));
        }
        let is_raw = util::is_raw_path(&photo.path);
        if is_raw {
            if viewer.raw.is_none() {
                viewer.raw = Some(crate::raw_develop::RawAdjustments::default());
            }
        } else {
            viewer.raw = None;
        }

        if self.viewer_textures.contains_key(&id) {
            let need_raw_base = is_raw
                && self
                    .raw_base
                    .as_ref()
                    .is_none_or(|(base_id, _)| *base_id != id);
            if !need_raw_base {
                viewer.loading = false;
                viewer.error = None;
                self.touch_viewer_texture(id);
                return;
            }
        }
        if same && viewer.loading {
            return;
        }
        if let Some(message) = unavailable {
            viewer.loading = false;
            viewer.downloading = None;
            viewer.error = Some(message);
            ctx.request_repaint();
            return;
        }
        viewer.loading = true;
        viewer.error = None;
        // Lazy cloud loading: an online-only photo is downloaded when opened.
        viewer.downloading = if crate::cloud::is_online_only(&photo.path) {
            Some(
                crate::cloud::provider_for(&photo.path)
                    .unwrap_or(crate::cloud::CloudProvider::Other),
            )
        } else {
            None
        };
        self.viewer_loader.request(id, photo.path.clone());
        ctx.request_repaint();
    }

    pub fn step_viewer(&mut self, ctx: &Context, delta: i32) {
        if delta == 0 {
            return;
        }
        let (target, entry, old_id, old_edited) = {
            let Some(viewer) = self.viewer.as_ref() else {
                return;
            };
            let mut target = viewer.nav.pos as i64 + delta as i64;
            while target >= 0 && (target as usize) < viewer.nav.playlist.len() {
                if self.viewer_entry_available(viewer.nav.playlist[target as usize]) {
                    break;
                }
                target += delta as i64;
            }
            if target < 0 || target as usize >= viewer.nav.playlist.len() {
                return;
            }
            let target = target as usize;
            let edited = viewer.edit.as_ref().is_some_and(|edit| edit.has_edits())
                || !viewer.edit_strokes.is_empty();
            (
                target,
                viewer.nav.playlist[target],
                viewer.current_id,
                edited,
            )
        };
        if matches!(entry, ViewerItem::Video(_)) {
            let Some(nav) = self
                .viewer
                .as_ref()
                .map(|viewer| viewer.nav.for_step(target, delta.signum() as f32))
            else {
                return;
            };
            self.open_media_resolved(ctx, nav);
            return;
        }
        if old_edited {
            self.viewer_textures.remove(&old_id);
            self.viewer_lru.retain(|&x| x != old_id);
        }
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        viewer.nav.go_to(target, delta.signum() as f32);
        viewer.zoom = 1.0;
        viewer.pan = egui::Vec2::ZERO;
        viewer.current_id = 0;
        viewer.loading = true;
        viewer.downloading = None;
        viewer.error = None;
        viewer.exif = None;
        viewer.raw = None;
        viewer.raw_status = None;
        viewer.raw_show_original = false;
        viewer.edit = None;
        viewer.edit_status = None;
        viewer.edit_loading = false;
        viewer.edit_failed = false;
        viewer.edit_strokes.clear();
        viewer.edit_tool = crate::image_edit::EditTool::Pen;
        viewer.edit_color = [255, 64, 64];
        viewer.wheel_acc = 0.0;
        viewer.wheel_lock = false;
        self.edit_base = None;
        self.raw_base = None;
        self.ensure_viewer_image(ctx);
    }

    /// Rebuild the viewer texture after a RAW develop slider changes or the
    /// before/after toggle changes.
    pub fn update_raw_preview(&mut self, ctx: &Context) {
        let Some((id, base)) = self.raw_base.as_ref() else {
            return;
        };
        let id = *id;
        let show_original = self
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.raw_show_original);
        let adj = self
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.raw.clone())
            .unwrap_or_default();
        let image = if show_original || adj.is_default() {
            base.clone()
        } else {
            crate::raw_develop::apply(base, &adj)
        };
        let texture = ctx.load_texture(
            format!("view-raw-{id:016x}-{}", self.frame),
            image,
            TextureOptions::LINEAR,
        );
        self.viewer_textures.insert(id, texture);
        self.touch_viewer_texture(id);
    }

    /// Create the drawing edit state from the loaded base image, if needed.
    pub fn ensure_edit_state(&mut self, ctx: &Context) -> bool {
        let current_id = {
            let Some(viewer) = self.viewer.as_ref() else {
                return false;
            };
            if viewer.edit.is_some() {
                return true;
            }
            viewer.current_id
        };
        let Some((base_id, base)) = self.edit_base.take() else {
            return false;
        };
        if base_id != current_id {
            return false;
        }
        let (strokes, tool, color) = self
            .viewer
            .as_mut()
            .map(|viewer| {
                (
                    std::mem::take(&mut viewer.edit_strokes),
                    viewer.edit_tool,
                    viewer.edit_color,
                )
            })
            .unwrap_or((Vec::new(), crate::image_edit::EditTool::Pen, [255, 64, 64]));
        let restored = !strokes.is_empty();
        let mut state = crate::image_edit::EditState::new(base);
        state.tool = tool;
        state.set_color_rgb(color);
        if restored {
            state.restore_strokes(strokes);
            self.update_edit_texture(ctx, &state, None);
        }
        let Some(viewer) = self.viewer.as_mut() else {
            return false;
        };
        if viewer.current_id != current_id {
            return false;
        }
        viewer.edit = Some(state);
        true
    }

    /// Load the current photo again when the Edit panel needs a base image.
    pub fn request_edit_base(&mut self, ctx: &Context) {
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        let id = viewer.current_id;
        if viewer.edit.is_some() || viewer.edit_loading || viewer.edit_failed || viewer.loading {
            return;
        }
        if self
            .edit_base
            .as_ref()
            .is_some_and(|(base_id, _)| *base_id == id)
        {
            return;
        }
        let Some(photo_index) = self.viewer_photo_index(viewer) else {
            return;
        };
        let Some(photo) = self.photos.get(photo_index) else {
            return;
        };
        if !util::is_editable_image_path(&photo.path) || crate::cloud::is_online_only(&photo.path) {
            return;
        }
        let path = photo.path.clone();
        if let Some(message) = self.unavailable_message(&path) {
            if let Some(viewer) = self.viewer.as_mut()
                && viewer.current_id == id
            {
                viewer.edit_failed = true;
                viewer.edit_status = Some(message);
            }
            return;
        }
        if let Some(viewer) = self.viewer.as_mut() {
            if viewer.current_id != id {
                return;
            }
            viewer.edit_loading = true;
        }
        self.viewer_loader.request(id, path);
        ctx.request_repaint();
    }

    /// Update the viewer texture after a drawing edit changes pixels.
    pub fn update_edit_texture(
        &mut self,
        ctx: &Context,
        edit: &crate::image_edit::EditState,
        dirty: Option<[usize; 4]>,
    ) {
        let Some(id) = self.viewer.as_ref().map(|viewer| viewer.current_id) else {
            return;
        };
        let [width, height] = edit.edited.resolution();
        if let Some([x0, y0, x1, y1]) = dirty {
            let x0 = x0.min(width);
            let y0 = y0.min(height);
            let x1 = x1.min(width);
            let y1 = y1.min(height);
            if x1 > x0 && y1 > y0 {
                let mut pixels = Vec::with_capacity((x1 - x0) * (y1 - y0));
                let source = edit.edited.pixels();
                for y in y0..y1 {
                    for x in x0..x1 {
                        pixels.push(source[y * width + x]);
                    }
                }
                let sub = ColorImage::new([x1 - x0, y1 - y0], pixels);
                if let Some(texture) = self.viewer_textures.get_mut(&id) {
                    texture.set_partial([x0, y0], sub, TextureOptions::LINEAR);
                    self.touch_viewer_texture(id);
                    return;
                }
            }
        }
        let texture = ctx.load_texture(
            format!("view-edit-{id:016x}-{}", self.frame),
            edit.edited.clone(),
            TextureOptions::LINEAR,
        );
        self.viewer_textures.insert(id, texture);
        self.touch_viewer_texture(id);
    }

    /// Save the edited image as a JPEG or PNG copy next to the original.
    pub fn export_edited_image(
        &self,
        photo: &Photo,
        format: crate::raw_develop::ExportFormat,
        edit: &crate::image_edit::EditState,
    ) -> Result<PathBuf, String> {
        crate::raw_develop::save_image_copy(&edit.edited, &photo.path, format)
    }

    /// Save the adjusted RAW preview as a JPEG or PNG copy next to the original.
    pub fn export_raw_preview(
        &mut self,
        photo: &Photo,
        format: crate::raw_develop::ExportFormat,
    ) -> Result<PathBuf, String> {
        let Some((base_id, base)) = self.raw_base.as_ref() else {
            return Err("the RAW preview is not ready yet".to_string());
        };
        if *base_id != photo.id() {
            return Err("the RAW preview is not ready yet".to_string());
        }
        let adj = self
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.raw.clone())
            .unwrap_or_default();
        crate::raw_develop::save_copy(base, &adj, &photo.path, format)
    }

    pub fn zoom_viewer(&mut self, factor: f32) {
        if let Some(viewer) = self.viewer.as_mut() {
            let zoom = (viewer.zoom * factor).clamp(1.0, 8.0);
            viewer.zoom = zoom;
            if zoom <= 1.0001 {
                viewer.zoom = 1.0;
                viewer.pan = egui::Vec2::ZERO;
            }
        }
    }

    pub fn reset_viewer_zoom(&mut self) {
        if let Some(viewer) = self.viewer.as_mut() {
            viewer.zoom = 1.0;
            viewer.pan = egui::Vec2::ZERO;
        }
    }

    /// Keep the current viewer texture and evict the oldest unused ones.
    pub(super) fn touch_viewer_texture(&mut self, id: u64) {
        self.viewer_lru.retain(|&x| x != id);
        self.viewer_lru.push(id);
        let current = self.viewer.as_ref().map(|v| v.current_id);
        let evict_oldest = |lru: &mut Vec<u64>, textures: &mut HashMap<u64, TextureHandle>| {
            if let Some(pos) = lru.iter().position(|&x| Some(x) != current) {
                let oldest = lru.remove(pos);
                textures.remove(&oldest);
            }
        };
        while self.viewer_lru.len() > MAX_VIEWER_TEXTURES {
            let before = self.viewer_lru.len();
            evict_oldest(&mut self.viewer_lru, &mut self.viewer_textures);
            if self.viewer_lru.len() == before {
                break;
            }
        }
        loop {
            let total: usize = self
                .viewer_textures
                .values()
                .map(|texture| texture.byte_size())
                .sum();
            if total <= MAX_VIEWER_TEXTURE_BYTES || self.viewer_lru.len() <= 1 {
                break;
            }
            let before = self.viewer_lru.len();
            evict_oldest(&mut self.viewer_lru, &mut self.viewer_textures);
            if self.viewer_lru.len() == before {
                break;
            }
        }
    }
}
